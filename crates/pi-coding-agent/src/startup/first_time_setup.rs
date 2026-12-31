//! First-time setup: theme choice and analytics opt-in — upstream
//! `showFirstTimeSetup` (`cli/startup-ui.ts`) and
//! `FirstTimeSetupComponent`.
//!
//! Gated exactly like upstream `shouldRunFirstTimeSetup`: experimental
//! features on (`PI_EXPERIMENTAL=1`), the default agent directory (no
//! `PI_CODING_AGENT_DIR`), and no `settings.json` yet. Deviation: the theme
//! is not previewed live while the cursor moves; the choice applies from
//! the first frame.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::{ConfigSources, SETTINGS_FILE_NAME};

/// Theme rows: `(settings value, label)`.
const THEME_OPTIONS: [(&str, &str); 3] = [
    (
        pi_tui::theme::SYSTEM_THEME_NAME,
        "System (matches your terminal colors)",
    ),
    ("dark", "Dark"),
    ("light", "Light"),
];

/// Analytics rows: `(enableAnalytics, label)`.
const ANALYTICS_OPTIONS: [(bool, &str); 2] =
    [(true, "Share anonymous usage data"), (false, "Don't share")];

const WELCOME: &str = "Welcome to pi, the minimal coding agent.";

/// The answers of a completed setup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstTimeSetupResult {
    /// The `theme` to store.
    pub theme: String,
    /// The `enableAnalytics` to store.
    pub share_analytics: bool,
}

/// The settings file setup would create.
fn settings_path() -> Option<PathBuf> {
    crate::paths::agent_dir().map(|dir| dir.join(SETTINGS_FILE_NAME))
}

/// Upstream `shouldRunFirstTimeSetup`.
pub fn should_run_first_time_setup() -> bool {
    if !crate::experimental::experimental_features_enabled() {
        return false;
    }
    if std::env::var_os(crate::paths::ENV_AGENT_DIR).is_some() {
        return false;
    }
    settings_path().is_some_and(|path| !path.exists())
}

/// Ask both questions. `None` when the user skipped setup (`Esc`).
pub fn prompt() -> Option<FirstTimeSetupResult> {
    let themes: Vec<String> = THEME_OPTIONS
        .iter()
        .map(|(_, label)| label.to_string())
        .collect();
    let theme = super::selector::select(&format!("{WELCOME}\n\nPick a theme."), &themes)?;
    let analytics: Vec<String> = ANALYTICS_OPTIONS
        .iter()
        .map(|(_, label)| label.to_string())
        .collect();
    let share = super::selector::select(
        &format!(
            "{WELCOME}\n\nOpt-in to anonymous usage data sharing?\nOpting in stores a tracking identifier in settings.json and enables anonymous\nusage analytics. You can make changes anytime in settings.json."
        ),
        &analytics,
    )?;
    Some(FirstTimeSetupResult {
        theme: THEME_OPTIONS[theme].0.to_string(),
        share_analytics: ANALYTICS_OPTIONS[share].0,
    })
}

/// Persist `result` into the settings file at `path`.
pub fn save(path: &Path, result: &FirstTimeSetupResult) -> anyhow::Result<()> {
    let sources = ConfigSources {
        user: Some(path.to_path_buf()),
        project: None,
    };
    crate::config::save_user_setting(&sources, "theme", Value::String(result.theme.clone()))?;
    crate::config::save_user_setting(
        &sources,
        "enableAnalytics",
        Value::Bool(result.share_analytics),
    )?;
    Ok(())
}

/// Run setup when it applies (interactive launches only). Errors writing
/// the file are reported and never stop startup.
pub fn run_if_needed(interactive: bool) {
    if !interactive || !should_run_first_time_setup() || !super::selector::is_available() {
        return;
    }
    let (Some(result), Some(path)) = (prompt(), settings_path()) else {
        return;
    };
    if let Err(err) = save(&path, &result) {
        eprintln!("pi: could not save first-time setup: {err}");
    }
}
