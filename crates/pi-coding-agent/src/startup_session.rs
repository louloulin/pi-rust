//! Which session a run starts on — upstream `createSessionManager`,
//! `validateForkFlags` and `validateSessionIdFlags` (`main.ts`).
//!
//! The flags are resolved once, for every mode, into a [`SessionPlan`]; each
//! mode then turns the plan into its own session handle.
//!
//! Precedence (upstream): `--no-session` > `--fork` > `--session` >
//! `--resume` > `--continue` > `--session-id` > a fresh session.

use std::path::{Path, PathBuf};

use crate::cli::Cli;
use crate::commands::resume::{list_resumable, resolve as resolve_reference, SessionRef};
use crate::session_store::{new_session_id, StorageKind};

/// The session a run starts on.
#[derive(Debug, Clone)]
pub enum SessionPlan {
    /// `--no-session`: nothing is read or written.
    InMemory {
        /// Id reported for the in-memory session.
        session_id: String,
    },
    /// Attach a stored session (`--session`, `--continue`, `--fork`, …).
    Existing(SessionRef),
    /// Start a new session file with this id.
    New {
        /// Id of the new session.
        session_id: String,
    },
    /// `--resume` without a value: let the user pick (interactive only).
    Picker,
}

impl SessionPlan {
    /// The id the run starts with.
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::InMemory { session_id } | Self::New { session_id } => Some(session_id),
            Self::Existing(reference) => Some(&reference.session_id),
            Self::Picker => None,
        }
    }

    /// Path of the session file, for a stored or new session.
    pub fn database(&self, session_dir: &Path, storage: StorageKind) -> Option<PathBuf> {
        match self {
            Self::Existing(reference) => Some(reference.database.clone()),
            Self::New { session_id } => {
                Some(session_dir.join(crate::session_store::session_file_name(
                    storage,
                    &crate::session_store::iso_timestamp_now(),
                    session_id,
                )))
            }
            Self::InMemory { .. } | Self::Picker => None,
        }
    }
}

/// Upstream `assertValidSessionId`.
pub fn validate_session_id(id: &str) -> Result<(), String> {
    let bytes = id.as_bytes();
    let edge_ok = |b: Option<&u8>| b.is_some_and(u8::is_ascii_alphanumeric);
    let body_ok = bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if body_ok && edge_ok(bytes.first()) && edge_ok(bytes.last()) {
        Ok(())
    } else {
        Err("Session id must be non-empty, contain only alphanumeric characters, '-', '_', and '.', and start and end with an alphanumeric character".to_string())
    }
}

/// Reject flag combinations upstream rejects (`--fork` / `--session-id`
/// with the other session selectors).
pub fn validate_session_flags(cli: &Cli) -> Result<(), String> {
    let resume = cli.resume.is_some();
    if cli.fork.is_some() {
        let conflicts: Vec<&str> = [
            (cli.session.is_some(), "--session"),
            (cli.continue_requested(), "--continue"),
            (resume, "--resume"),
            (cli.no_session, "--no-session"),
        ]
        .into_iter()
        .filter_map(|(set, flag)| set.then_some(flag))
        .collect();
        if !conflicts.is_empty() {
            return Err(format!(
                "--fork cannot be combined with {}",
                conflicts.join(", ")
            ));
        }
    }
    if let Some(id) = cli.session_id.as_deref() {
        let conflicts: Vec<&str> = [
            (cli.session.is_some(), "--session"),
            (cli.continue_requested(), "--continue"),
            (resume, "--resume"),
        ]
        .into_iter()
        .filter_map(|(set, flag)| set.then_some(flag))
        .collect();
        if !conflicts.is_empty() {
            return Err(format!(
                "--session-id cannot be combined with {}",
                conflicts.join(", ")
            ));
        }
        validate_session_id(id)?;
    }
    Ok(())
}

fn looks_like_path(arg: &str) -> bool {
    arg.contains('/') || arg.contains('\\') || arg.ends_with(".jsonl") || arg.ends_with(".sqlite")
}

/// Find a stored session by path, exact id or id prefix (upstream
/// `resolveSessionPath`, minus the cross-project search).
pub fn find_session(session_dir: &Path, arg: &str) -> Option<SessionRef> {
    if looks_like_path(arg) {
        return resolve_reference(session_dir, arg).ok();
    }
    let sessions = list_resumable(session_dir).ok()?;
    let exact = sessions.iter().position(|s| s.session_id == arg);
    let index = exact.or_else(|| sessions.iter().position(|s| s.session_id.starts_with(arg)))?;
    sessions.into_iter().nth(index)
}

/// Resolve the session flags into a [`SessionPlan`].
///
/// Errors carry upstream's message text; the caller prints `Error: …` and
/// exits 1.
pub fn plan_session(cli: &Cli, session_dir: &Path) -> Result<SessionPlan, String> {
    if cli.no_session {
        return Ok(SessionPlan::InMemory {
            session_id: cli.session_id.clone().unwrap_or_else(new_session_id),
        });
    }

    if let Some(source) = cli.fork.as_deref() {
        if let Some(id) = cli.session_id.as_deref() {
            if find_exact(session_dir, id).is_some() {
                return Err(format!("Session already exists with id '{id}'"));
            }
        }
        let source = find_session(session_dir, source)
            .ok_or_else(|| format!("No session found matching '{source}'"))?;
        let created = crate::commands::tree::clone_session_with_id(
            session_dir,
            &source.database,
            &source.session_id,
            cli.session_id.as_deref(),
        )
        .map_err(|err| err.to_string())?;
        return resolve_reference(session_dir, &created.path.to_string_lossy())
            .map(SessionPlan::Existing)
            .map_err(|err| err.to_string());
    }

    if let Some(arg) = cli.session.as_deref() {
        return match find_session(session_dir, arg) {
            Some(reference) => Ok(SessionPlan::Existing(reference)),
            None if looks_like_path(arg) => Err(format!("No session found matching '{arg}'")),
            // Rust extension: an unknown plain id starts a session with it.
            None => Ok(SessionPlan::New {
                session_id: arg.to_string(),
            }),
        };
    }

    if cli.resume_picker() {
        return Ok(SessionPlan::Picker);
    }
    if let Some(arg) = cli.resume_target() {
        return find_session(session_dir, arg)
            .map(SessionPlan::Existing)
            .ok_or_else(|| format!("No session found matching '{arg}'"));
    }

    if let Some(target) = cli.continue_.as_ref() {
        if let Some(arg) = target.as_deref() {
            return Ok(find_session(session_dir, arg).map_or_else(
                || SessionPlan::New {
                    session_id: arg.to_string(),
                },
                SessionPlan::Existing,
            ));
        }
        let recent = list_resumable(session_dir)
            .ok()
            .and_then(|sessions| sessions.into_iter().next());
        return Ok(recent.map_or_else(
            || SessionPlan::New {
                session_id: new_session_id(),
            },
            SessionPlan::Existing,
        ));
    }

    if let Some(id) = cli.session_id.as_deref() {
        if let Some(reference) = find_exact(session_dir, id) {
            return Ok(SessionPlan::Existing(reference));
        }
        eprintln!(
            "Warning: No project session found with id '{id}'; creating a new session with that id."
        );
        return Ok(SessionPlan::New {
            session_id: id.to_string(),
        });
    }

    Ok(SessionPlan::New {
        session_id: new_session_id(),
    })
}

fn find_exact(session_dir: &Path, id: &str) -> Option<SessionRef> {
    list_resumable(session_dir)
        .ok()?
        .into_iter()
        .find(|session| session.session_id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cli(args: &[&str]) -> Cli {
        let mut full = vec!["pi"];
        full.extend_from_slice(args);
        Cli::try_parse_from_args(full).expect("parses")
    }

    #[test]
    fn session_ids_follow_upstream_rules() {
        assert!(validate_session_id("abc-1.2_x").is_ok());
        for bad in ["", "-a", "a-", "a b", "a/b"] {
            assert!(validate_session_id(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn fork_and_session_id_conflicts_are_rejected() {
        let err = validate_session_flags(&cli(&["--fork", "x", "-c", "--no-session"]))
            .expect_err("conflict");
        assert_eq!(
            err,
            "--fork cannot be combined with --continue, --no-session"
        );
        let err = validate_session_flags(&cli(&["--session-id", "abc", "--session", "x"]))
            .expect_err("conflict");
        assert_eq!(err, "--session-id cannot be combined with --session");
    }

    #[test]
    fn no_session_wins() {
        let dir = std::env::temp_dir().join("pi-startup-session-none");
        let plan = plan_session(&cli(&["--no-session", "-c"]), &dir).expect("plans");
        assert!(matches!(plan, SessionPlan::InMemory { .. }));
    }
}
