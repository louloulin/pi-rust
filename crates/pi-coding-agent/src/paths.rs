//! Path helpers shared by the resource loaders.
//!
//! Rust port of the parts of `utils/paths.ts` and `config.ts` the skill /
//! context-file loaders need. Everything here is lexical (no globbing, no
//! filesystem walks) so the helpers are cheap and testable.

use std::path::{Component, Path, PathBuf};

/// The config directory pi keeps its project-local state in (`.pi`).
pub const CONFIG_DIR_NAME: &str = ".pi";

/// The user's home directory (`$HOME`, else `%USERPROFILE%`).
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
}

/// Environment variable that relocates the agent config directory
/// (upstream `ENV_AGENT_DIR`).
pub const ENV_AGENT_DIR: &str = "PI_CODING_AGENT_DIR";

/// The global agent config directory (`~/.pi/agent`).
///
/// `$PI_CODING_AGENT_DIR` wins when set, matching upstream `getAgentDir`
/// (tilde-expanded against `$HOME`).
pub fn agent_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(ENV_AGENT_DIR) {
        let expanded = expand_tilde(Path::new(&dir), Path::new("."));
        return Some(expanded);
    }
    home_dir().map(|home| home.join(CONFIG_DIR_NAME).join("agent"))
}

/// The global agent config directory, falling back to `./.pi/agent` when
/// no home directory is known.
pub fn agent_dir_or_default() -> PathBuf {
    agent_dir().unwrap_or_else(|| PathBuf::from(CONFIG_DIR_NAME).join("agent"))
}

/// Encode a working directory into the directory name upstream's
/// `SessionManager` uses (`session-manager.ts:480`, `getDefaultSessionDirPath`):
/// one leading `/` is dropped, every remaining `/`, `\\` and `:` becomes
/// `-`, and the result is wrapped in `--`.
///
/// ```text
/// /Users/ada/src/pi  ->  --Users-ada-src-pi--
/// ```
///
/// The wrapping is what makes the encoding injective enough to read back:
/// without it, `/a/b` and `/a-b` would collide on the same directory, and a
/// session started in one project would be offered in another.
pub fn encode_cwd(cwd: &Path) -> String {
    let raw = cwd.to_string_lossy();
    let trimmed = raw.strip_prefix('/').unwrap_or(&raw);
    format!("--{}--", trimmed.replace(['/', '\\', ':'], "-"))
}

/// The default session directory for `cwd`: `~/.pi/agent/sessions/--<cwd>--`,
/// or `./.pi/agent/sessions/--<cwd>--` when no home directory is known.
///
/// This is upstream's layout, and matching it is the point: a session the
/// Rust port writes has to be findable by the TypeScript build (and the
/// reverse), which is impossible while one side uses `~/.pi/sessions/`
/// and the other `~/.pi/agent/sessions/<cwd>/`.
///
/// Shared by the CLI's default and the interactive exit hint, which appends
/// `--session-dir` only when the session lives somewhere else
/// (`format_resume_command`).
pub fn default_session_dir_for(cwd: &Path) -> PathBuf {
    agent_dir_or_default()
        .join("sessions")
        .join(encode_cwd(cwd))
}

/// [`default_session_dir_for`] for the current working directory.
pub fn default_session_dir() -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    default_session_dir_for(&normalize_lexically(&cwd))
}

/// The cross-session prompt history file (`~/.pi/agent/history.jsonl`).
pub fn history_file_path() -> PathBuf {
    agent_dir_or_default().join("history.jsonl")
}

/// The credential store (`~/.pi/agent/auth.json`), one credential per
/// provider id. Read by the router's [`FileCredentialStore`] and written by
/// `/login` (upstream `getAuthPath`).
///
/// [`FileCredentialStore`]: pi_ai::FileCredentialStore
pub fn auth_json_path() -> PathBuf {
    agent_dir_or_default().join("auth.json")
}

/// The directory under `~/.pi/agent/` that captures transient
/// startup-time notices (extension load failures, schema warnings, the
/// list of loaded extensions). Kept separate from `history.jsonl` and
/// the session database so a long-running TUI cannot accidentally
/// truncate either when reopening the log.
pub fn logs_dir() -> Option<PathBuf> {
    agent_dir().map(|dir| dir.join("logs"))
}

/// The startup notice log (`~/.pi/agent/logs/pi.log`).
///
/// Append-only; each line is prefixed with a Unix-second timestamp so
/// the file stays greppable across launches. The interactive driver
/// never writes here — only the CLI startup sequence does, when stderr
/// would otherwise clobber the TUI's first frame.
pub fn startup_log_path() -> Option<PathBuf> {
    logs_dir().map(|dir| dir.join("pi.log"))
}

/// Collapse `.` / `..` components without touching the filesystem.
pub fn normalize_lexically(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !result.pop() {
                    result.push("..");
                }
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}

/// Resolve `path` against the process working directory when relative,
/// then normalise it lexically.
pub fn absolute(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    normalize_lexically(&joined)
}

/// Resolve `path` against `base` when relative (upstream `resolvePath`).
pub fn resolve_against(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        normalize_lexically(path)
    } else {
        normalize_lexically(&base.join(path))
    }
}

/// Expand a leading `~` / `~/` to the home directory.
///
/// Falls back to `base` when no home directory is known so the caller
/// still produces a path it can report.
pub fn expand_tilde(path: &Path, base: &Path) -> PathBuf {
    let Some(raw) = path.to_str() else {
        return path.to_path_buf();
    };

    if raw == "~" {
        return home_dir().unwrap_or_else(|| base.to_path_buf());
    }

    let Some(rest) = raw.strip_prefix("~/") else {
        return path.to_path_buf();
    };

    match home_dir() {
        Some(home) => home.join(rest),
        None => base.join(rest),
    }
}

/// Real path of `path`, falling back to a lexical absolute path when the
/// target does not exist (`canonicalizePath` on the TS side).
pub fn canonicalize(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| absolute(path))
}

/// Canonicalize the deepest existing ancestor of `path` and re-append the
/// still-missing tail. Used when comparing a path that may not have been
/// created yet (e.g. an agent config dir) against one that exists.
pub fn canonicalize_allow_missing(path: &Path) -> PathBuf {
    let absolute_path = absolute(path);
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut current = absolute_path.as_path();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(current) {
            let mut out = canonical;
            for part in missing.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (current.parent(), current.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_os_string());
                current = parent;
            }
            _ => return absolute_path,
        }
    }
}

/// Strip a leading UTF-8 BOM.
pub fn strip_bom(content: &str) -> &str {
    content.strip_prefix('\u{feff}').unwrap_or(content)
}

/// Environment variable that relocates the session directory
/// (upstream `ENV_SESSION_DIR`).
pub const ENV_SESSION_DIR: &str = "PI_CODING_AGENT_SESSION_DIR";

/// The session directory for this run, upstream's priority
/// (`main.ts`): `--session-dir` > `$PI_CODING_AGENT_SESSION_DIR` >
/// `sessionDir` in settings (project over user) > the cwd-scoped default.
///
/// `~` is expanded in the env and settings values, as upstream's
/// `expandTildePath` / `normalizePath` do.
pub fn resolve_session_dir(flag: Option<&Path>) -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    if let Some(flag) = flag {
        return flag.to_path_buf();
    }
    if let Some(env) = std::env::var_os(ENV_SESSION_DIR).filter(|value| !value.is_empty()) {
        return expand_tilde(Path::new(&env), &cwd);
    }
    if let Some(configured) = settings_session_dir(&cwd) {
        return expand_tilde(Path::new(&configured), &cwd);
    }
    default_session_dir()
}

/// `sessionDir` from the trusted project settings or the user settings
/// (project over user, the files `config::ConfigSources::discover` names).
fn settings_session_dir(cwd: &Path) -> Option<String> {
    let read = |path: &Path| -> Option<String> {
        let content = std::fs::read_to_string(path).ok()?;
        let value: serde_json::Value = serde_json::from_str(strip_bom(&content)).ok()?;
        value
            .get("sessionDir")?
            .as_str()
            .filter(|dir| !dir.trim().is_empty())
            .map(str::to_string)
    };
    let sources = crate::config::ConfigSources::discover(cwd);
    sources
        .project
        .as_deref()
        .and_then(read)
        .or_else(|| sources.user.as_deref().and_then(read))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalises_lexically() {
        assert_eq!(
            normalize_lexically(Path::new("/a/b/../c/./d")),
            PathBuf::from("/a/c/d")
        );
        assert_eq!(
            normalize_lexically(Path::new("a/./b")),
            PathBuf::from("a/b")
        );
    }

    #[test]
    fn resolves_relative_paths_against_a_base() {
        assert_eq!(
            resolve_against(Path::new("/base"), Path::new("skills")),
            PathBuf::from("/base/skills")
        );
        assert_eq!(
            resolve_against(Path::new("/base"), Path::new("/abs")),
            PathBuf::from("/abs")
        );
    }

    #[test]
    fn expands_tilde_and_keeps_other_paths() {
        if let Some(home) = home_dir() {
            assert_eq!(
                expand_tilde(Path::new("~/.pi/agent"), Path::new("/fallback")),
                home.join(".pi/agent")
            );
        }
        assert_eq!(
            expand_tilde(Path::new("/abs/path"), Path::new("/fallback")),
            PathBuf::from("/abs/path")
        );
    }

    #[test]
    fn strips_a_leading_bom() {
        assert_eq!(strip_bom("\u{feff}hello"), "hello");
        assert_eq!(strip_bom("hello"), "hello");
    }

    #[test]
    fn encodes_a_cwd_the_way_upstream_does() {
        assert_eq!(
            encode_cwd(Path::new("/Users/ada/src/pi")),
            "--Users-ada-src-pi--"
        );
        // Only the *leading* separator is dropped, so the result never
        // starts with a bare `-`.
        assert_eq!(encode_cwd(Path::new("/a/b")), "--a-b--");
        // Windows-style separators and drive colons collapse too.
        assert_eq!(encode_cwd(Path::new("/c:/x/y")), "--c--x-y--");
    }

    #[test]
    fn the_default_session_dir_is_the_cwd_scoped_upstream_path() {
        let dir = default_session_dir_for(Path::new("/Users/ada/src/pi"));
        assert!(dir.ends_with("sessions/--Users-ada-src-pi--"), "{dir:?}");
    }

    #[test]
    fn absolute_paths_stay_absolute() {
        assert_eq!(absolute(Path::new("/a/b")), PathBuf::from("/a/b"));
    }
}
