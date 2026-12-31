//! "Trust project folder?" at interactive startup — upstream
//! `resolveProjectTrusted` (`core/project-trust.ts`) with
//! `defaultProjectTrust: ask | always | never`.
//!
//! The decision itself is [`crate::workspace_trust::establish`]: the
//! surface scan, the digest-bound saved decision and the precedence of
//! `PI_WORKSPACE_TRUST` / `--approve` / `defaultProjectTrust: "always"` all
//! live there. This module only supplies the prompt, so an interactive
//! launch can answer the question up front instead of starting untrusted and
//! asking the user to run `/trust`.
//!
//! Deviation from upstream: the answer is always persisted bound to the
//! surface digest (`TrustSource::Prompt`), so upstream's parent-folder and
//! session-only rows are not offered — a parent's record would not carry
//! this directory's digest, and a session-only answer could not be seen by
//! the later trust reads of this process. `Esc` leaves the folder untrusted
//! for this run without saving anything.

use std::path::Path;

use crate::cli::Cli;
use crate::config::SETTINGS_FILE_NAME;
use crate::paths::CONFIG_DIR_NAME;
use crate::trust::{DefaultProjectTrust, ProjectTrustStore, TrustError};
use crate::workspace_trust::{establish, trust_env_override, TrustInputs, WorkspaceTrustSurface};

/// The options of the prompt, in display order: `(label, trusted)`.
const OPTIONS: [(&str, bool); 2] = [("Trust", true), ("Do not trust", false)];

/// Upstream `formatProjectTrustPrompt`, plus what the folder declares.
pub fn format_prompt(cwd: &Path, surface: &WorkspaceTrustSurface) -> String {
    let mut text = format!(
        "Trust project folder?\n{}\n\nThis allows pi to load {CONFIG_DIR_NAME} settings and resources, install missing project packages, and execute project extensions.",
        cwd.display()
    );
    let found = surface.summary();
    if !found.is_empty() {
        text.push_str(&format!("\nFound: {found}"));
    }
    text
}

/// The project-trust answer for `cwd` at startup.
///
/// Non-interactive targets (and an interactive launch without a terminal)
/// keep the prompt-free resolution of
/// [`crate::resource_loader::resolve_cli_project_trust_for`]. An interactive
/// launch with `defaultProjectTrust: "ask"` (the default) and no saved
/// decision asks; `"never"` never asks.
pub fn resolve_startup_trust(cli: &Cli, cwd: &Path, interactive: bool) -> bool {
    let agent_dir = crate::paths::agent_dir_or_default();
    if !interactive || !super::selector::is_available() {
        return crate::resource_loader::resolve_cli_project_trust_for(cli, cwd, &agent_dir).0;
    }
    let default_trust =
        crate::config::load_default_project_trust(Some(&agent_dir.join(SETTINGS_FILE_NAME)));
    let inputs = TrustInputs {
        cli_trust: cli.trust_override(),
        trust_all_workspaces: default_trust == DefaultProjectTrust::Always,
        env_override: trust_env_override(),
        interactive: default_trust == DefaultProjectTrust::Ask,
    };
    let store = ProjectTrustStore::new(&agent_dir);
    establish(cwd, &store, &inputs, |surface| {
        let labels: Vec<String> = OPTIONS.iter().map(|(label, _)| label.to_string()).collect();
        match super::selector::select(&format_prompt(cwd, surface), &labels) {
            Some(index) => Ok(OPTIONS[index].1),
            // Not an answer: nothing is saved, and the folder stays
            // untrusted for this run.
            None => Err(TrustError::Scan {
                path: cwd.to_path_buf(),
                message: "the trust prompt was dismissed".to_string(),
            }),
        }
    })
    .is_ok_and(|state| state.trusted)
}
