//! The `settings.json` keys the built-in tools read.
//!
//! Upstream reads these through `SettingsManager` (`getShellPath`,
//! `getShellCommandPrefix`, `getDefaultTools`). This is a narrow view over
//! [`crate::config::load_settings`], so the tools share the one settings
//! loader: the same trust gate on the project file, the same migrations and
//! the same `defaultTools` merge rule.

#![cfg(not(target_arch = "wasm32"))]

use std::path::{Path, PathBuf};

use crate::config::{load_settings, ConfigSources};

/// Tool-related settings, merged across the user and project files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolSettings {
    /// `shellPath`: explicit shell for `bash` and `!cmd`.
    pub shell_path: Option<PathBuf>,
    /// `shellCommandPrefix`: text prepended (plus a newline) to every shell
    /// command, e.g. `shopt -s expand_aliases`.
    pub shell_command_prefix: Option<String>,
    /// The resolved `defaultTools` selection, or `None` when no file sets it.
    pub default_tools: Option<Vec<String>>,
}

impl ToolSettings {
    /// Load from the default settings locations for `cwd`. The project file
    /// is only read when `cwd` is a trusted project.
    pub fn load(cwd: &Path) -> Self {
        Self::load_from(&ConfigSources::discover(cwd))
    }

    /// Load from explicit settings files.
    pub fn load_from(sources: &ConfigSources) -> Self {
        let settings = load_settings(sources);
        Self {
            shell_path: settings.shell_path(),
            shell_command_prefix: settings
                .shell_command_prefix()
                .filter(|prefix| !prefix.is_empty()),
            default_tools: settings.default_tools(),
        }
    }
}
