//! The stored session's working directory no longer exists — upstream
//! `core/session-cwd.ts` and `promptForMissingSessionCwd` (`main.ts`).
//!
//! The Rust port always runs in the process cwd, so "continue" changes
//! nothing but the user's awareness; "cancel" exits. Non-interactive modes
//! fail with upstream's error instead of prompting.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::startup_session::SessionPlan;

/// A session whose recorded cwd is missing (upstream `SessionCwdIssue`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionCwdIssue {
    /// The session file.
    pub session_file: PathBuf,
    /// The cwd recorded in the session header.
    pub session_cwd: String,
    /// Where the session will run instead.
    pub fallback_cwd: PathBuf,
}

/// Upstream `getMissingSessionCwdIssue`: `None` when the session records no
/// cwd or the recorded cwd exists.
pub fn missing_session_cwd(
    session_file: &Path,
    session_cwd: Option<&str>,
    fallback_cwd: &Path,
) -> Option<SessionCwdIssue> {
    let session_cwd = session_cwd.filter(|cwd| !cwd.is_empty())?;
    if Path::new(session_cwd).exists() {
        return None;
    }
    Some(SessionCwdIssue {
        session_file: session_file.to_path_buf(),
        session_cwd: session_cwd.to_string(),
        fallback_cwd: fallback_cwd.to_path_buf(),
    })
}

/// Upstream `formatMissingSessionCwdError`.
pub fn format_error(issue: &SessionCwdIssue) -> String {
    format!(
        "Stored session working directory does not exist: {}\nSession file: {}\nCurrent working directory: {}",
        issue.session_cwd,
        issue.session_file.display(),
        issue.fallback_cwd.display()
    )
}

/// Upstream `formatMissingSessionCwdPrompt`.
pub fn format_prompt(issue: &SessionCwdIssue) -> String {
    format!(
        "cwd from session file does not exist\n{}\n\ncontinue in current cwd\n{}",
        issue.session_cwd,
        issue.fallback_cwd.display()
    )
}

/// Check the session `plan` selected. `Some(code)` means startup must stop
/// with that exit code: the user cancelled the prompt (0), or a
/// non-interactive mode cannot ask (1).
pub fn check_session_plan(plan: &SessionPlan, interactive: bool) -> Option<ExitCode> {
    let SessionPlan::Existing(reference) = plan else {
        return None;
    };
    let fallback = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let issue = missing_session_cwd(&reference.database, reference.cwd.as_deref(), &fallback)?;
    if !interactive || !super::selector::is_available() {
        eprintln!("Error: {}", format_error(&issue));
        return Some(ExitCode::from(1));
    }
    let options = ["Continue".to_string(), "Cancel".to_string()];
    match super::selector::select(&format_prompt(&issue), &options) {
        Some(0) => None,
        _ => Some(ExitCode::SUCCESS),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_existing_or_missing_cwd_is_not_an_issue() {
        let here = std::env::current_dir().unwrap();
        let file = Path::new("/tmp/session.jsonl");
        assert!(missing_session_cwd(file, None, &here).is_none());
        assert!(missing_session_cwd(file, Some(&here.display().to_string()), &here).is_none());
        let issue = missing_session_cwd(file, Some("/definitely/not/here/pi"), &here).unwrap();
        assert!(format_prompt(&issue).starts_with("cwd from session file does not exist"));
    }
}
