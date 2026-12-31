//! Extension CLI flag values — the Rust half of upstream's
//! `runtime.flagValues` (`core/extensions/loader.ts`, filled by
//! `agent-session-services.ts` from the CLI's unknown `--flag[=value]`
//! options).
//!
//! The CLI records the unknown flags once, before any host boots, with
//! [`set_cli_flag_values`]. Every [`crate::JsExtensionHost`] then hands them
//! to its shim right after the prelude loads, so `pi.getFlag(name)` answers
//! the command-line value (a boolean flag: `true`; a string flag: the value)
//! and falls back to the declared default otherwise. Process-wide because
//! `/reload` boots a fresh host from the same command line.

use std::sync::{Mutex, OnceLock};

use serde::Deserialize;

fn values() -> &'static Mutex<Vec<(String, Option<String>)>> {
    static VALUES: OnceLock<Mutex<Vec<(String, Option<String>)>>> = OnceLock::new();
    VALUES.get_or_init(|| Mutex::new(Vec::new()))
}

/// Record the command line's extension flags: `(name, Some(value))` for
/// `--name value` / `--name=value`, `(name, None)` for a bare `--name`.
pub fn set_cli_flag_values(flags: Vec<(String, Option<String>)>) {
    *values()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = flags;
}

/// The recorded flags.
pub fn cli_flag_values() -> Vec<(String, Option<String>)> {
    values()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// The recorded flags as the JSON object the shim reads: a string value, or
/// `true` for a bare flag. A later duplicate wins, as upstream's `Map.set`.
pub(crate) fn cli_flag_values_json() -> String {
    let mut map = serde_json::Map::new();
    for (name, value) in cli_flag_values() {
        let value = match value {
            Some(value) => serde_json::Value::String(value),
            None => serde_json::Value::Bool(true),
        };
        map.insert(name, value);
    }
    serde_json::Value::Object(map).to_string()
}

/// One flag an extension declared with `pi.registerFlag`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RegisteredFlag {
    /// Flag name without dashes.
    pub name: String,
    /// `"boolean"` or `"string"`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The extension's description, if it gave one.
    #[serde(default)]
    pub description: Option<String>,
}
