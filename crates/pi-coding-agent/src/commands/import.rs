//! `/import <path.jsonl>` — the file half of upstream `importFromJsonl`.
//!
//! Upstream `AgentSessionRuntime.importFromJsonl` (`agent-session-runtime.ts:359`)
//! resolves the path, refuses a missing file, copies it into the session
//! directory under a non-clashing name (unless it already lives there), and
//! resumes it. The resume itself is the driver's job; this module owns the
//! path rules so they can be tested without a TUI.

use std::path::{Path, PathBuf};

/// Why an import could not be prepared.
#[derive(Debug)]
pub enum ImportError {
    /// The input path does not exist (upstream `SessionImportFileNotFoundError`).
    NotFound(PathBuf),
    /// The file is not a readable session.
    Invalid(String),
    /// Copying into the session directory failed.
    Io(std::io::Error),
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(path) => write!(f, "File not found: {}", path.display()),
            Self::Invalid(message) => f.write_str(message),
            Self::Io(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for ImportError {}

/// A session file ready to be resumed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedImport {
    /// The file inside the session directory.
    pub path: PathBuf,
    /// The session id from its header.
    pub session_id: String,
    /// The working directory its header records (may be empty).
    pub cwd: String,
}

/// Resolve `input` against `cwd` (`~` expanded), like upstream `resolvePath`.
pub fn resolve_input(input: &str, cwd: &Path) -> PathBuf {
    let expanded = match input.strip_prefix("~/") {
        Some(rest) => crate::paths::home_dir()
            .map(|home| home.join(rest))
            .unwrap_or_else(|| PathBuf::from(input)),
        None => PathBuf::from(input),
    };
    crate::paths::resolve_against(cwd, &expanded)
}

/// The header of `path`, validated as a session file.
pub fn read_header(path: &Path) -> Result<crate::session_store::SessionHeader, ImportError> {
    if !path.is_file() {
        return Err(ImportError::NotFound(path.to_path_buf()));
    }
    match crate::session_store::read_session(path) {
        Ok(Some((header, _))) => Ok(header),
        Ok(None) => Err(ImportError::Invalid(format!(
            "{} holds no session",
            path.display()
        ))),
        Err(err) => Err(ImportError::Invalid(err)),
    }
}

/// Whether the session's recorded cwd is missing on this machine
/// (upstream `MissingSessionCwdError`). An empty cwd counts as present: there
/// is nothing to be missing.
pub fn cwd_is_missing(cwd: &str) -> bool {
    !cwd.is_empty() && !Path::new(cwd).is_dir()
}

/// Copy `source` into `session_dir` (created when absent) under a name that
/// does not clash, unless it already lives there.
pub fn copy_into_session_dir(source: &Path, session_dir: &Path) -> Result<PathBuf, ImportError> {
    std::fs::create_dir_all(session_dir).map_err(ImportError::Io)?;
    let file_name = source
        .file_name()
        .ok_or_else(|| ImportError::Invalid(format!("{} is not a file", source.display())))?;
    let mut destination = session_dir.join(file_name);
    let already_stored = std::fs::canonicalize(&destination)
        .ok()
        .zip(std::fs::canonicalize(source).ok())
        .is_some_and(|(a, b)| a == b);
    if !already_stored {
        let stem = destination
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let extension = destination
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();
        let mut suffix = 1;
        while destination.exists() {
            destination = session_dir.join(format!("{stem}-{suffix}{extension}"));
            suffix += 1;
        }
        std::fs::copy(source, &destination).map_err(ImportError::Io)?;
    }
    Ok(destination)
}

/// Resolve, validate and copy `input` into `session_dir`.
pub fn prepare_import(
    input: &str,
    cwd: &Path,
    session_dir: &Path,
) -> Result<PreparedImport, ImportError> {
    let source = resolve_input(input, cwd);
    let header = read_header(&source)?;
    let path = copy_into_session_dir(&source, session_dir)?;
    Ok(PreparedImport {
        path,
        session_id: header.id,
        cwd: header.cwd,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_session(path: &Path, id: &str) {
        std::fs::write(
            path,
            format!(
                "{{\"type\":\"session\",\"version\":3,\"id\":\"{id}\",\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"cwd\":\"/definitely/missing\"}}\n"
            ),
        )
        .expect("write");
    }

    #[test]
    fn copies_without_clobbering_and_reports_the_header() {
        let src_dir = tempfile::tempdir().expect("src");
        let sessions = tempfile::tempdir().expect("sessions");
        let source = src_dir.path().join("s.jsonl");
        write_session(&source, "abc");
        std::fs::write(sessions.path().join("s.jsonl"), "taken").expect("clash");

        let prepared =
            prepare_import(source.to_str().unwrap(), src_dir.path(), sessions.path()).expect("ok");
        assert_eq!(prepared.session_id, "abc");
        assert_eq!(prepared.path, sessions.path().join("s-1.jsonl"));
        assert!(cwd_is_missing(&prepared.cwd));
    }

    #[test]
    fn a_missing_file_is_reported_with_upstream_wording() {
        let dir = tempfile::tempdir().expect("dir");
        let err = prepare_import("nope.jsonl", dir.path(), dir.path()).unwrap_err();
        assert!(err.to_string().starts_with("File not found: "));
    }
}
