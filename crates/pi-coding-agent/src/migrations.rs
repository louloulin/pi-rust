//! One-time startup migrations.
//!
//! Rust port of `packages/coding-agent/src/migrations.ts` `runMigrations`:
//!
//! * [`migrate_auth_to_auth_json`] — legacy `oauth.json` and
//!   `settings.json` `apiKeys` → `auth.json` (mode `0600`), only when
//!   `auth.json` does not exist yet.
//! * [`migrate_keybindings_config_file`] — legacy keybinding ids in
//!   `keybindings.json` rewritten to their namespaced ids, on disk.
//! * [`migrate_extension_system`] — `commands/` → `prompts/` (global and
//!   project), plus deprecation warnings for `hooks/` and custom `tools/`.
//!
//! Every step is best effort: a migration that fails is skipped (and
//! reported), never a reason to refuse startup. Upstream's
//! `migrateSessionsFromAgentRoot` (a v0.30.0 bug) and `migrateToolsToBin`
//! (managed `fd` / `rg` binaries) have no counterpart here — this build
//! never wrote sessions to the agent root and does not manage those
//! binaries.
//!
//! Note on trust: renaming the project's `commands/` directory is a pure
//! rename that upstream performs before any trust decision, and so does this
//! port; nothing in the project is read or executed.

use std::path::Path;

use serde_json::{Map, Value};

use crate::paths::{strip_bom, CONFIG_DIR_NAME};
use crate::settings::with_settings_lock;

/// Upstream's migration guide, printed with deprecation warnings.
pub const MIGRATION_GUIDE_URL: &str =
    "https://github.com/earendil-works/pi/blob/main/packages/coding-agent/CHANGELOG.md#extensions-migration";

/// Upstream's extension documentation, printed with deprecation warnings.
pub const EXTENSIONS_DOC_URL: &str =
    "https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/extensions.md";

/// What [`run_migrations`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MigrationReport {
    /// Providers whose credentials moved into `auth.json`.
    pub migrated_auth_providers: Vec<String>,
    /// Whether `keybindings.json` was rewritten.
    pub keybindings_migrated: bool,
    /// Informational lines (`Migrated Global commands/ → prompts/`).
    pub messages: Vec<String>,
    /// Deprecated layouts the user has to move by hand.
    pub deprecation_warnings: Vec<String>,
}

impl MigrationReport {
    /// Report the result through the startup log (stderr outside the TUI).
    pub fn emit(&self) {
        if !self.migrated_auth_providers.is_empty() {
            crate::startup_log::log_message(&format!(
                "pi: migrated credentials to auth.json: {}",
                self.migrated_auth_providers.join(", ")
            ));
        }
        for message in &self.messages {
            crate::startup_log::log_message(&format!("pi: {message}"));
        }
        if self.deprecation_warnings.is_empty() {
            return;
        }
        for warning in &self.deprecation_warnings {
            crate::startup_log::log_message(&format!("pi: Warning: {warning}"));
        }
        crate::startup_log::log_message(&format!(
            "pi: Move your extensions to the extensions/ directory.\n    Migration guide: {MIGRATION_GUIDE_URL}\n    Documentation: {EXTENSIONS_DOC_URL}"
        ));
    }
}

/// Run every migration (upstream `runMigrations(cwd)`). Call once, early in
/// startup, before any settings or credentials are read.
pub fn run_migrations(agent_dir: &Path, cwd: &Path) -> MigrationReport {
    let mut report = MigrationReport {
        migrated_auth_providers: migrate_auth_to_auth_json(agent_dir),
        ..MigrationReport::default()
    };
    match crate::keybindings::migrate_keybindings_config_file(
        &agent_dir.join(crate::keybindings::KEYBINDINGS_FILE_NAME),
    ) {
        Ok(migrated) => report.keybindings_migrated = migrated,
        Err(err) => report.messages.push(format!(
            "Warning: could not migrate keybindings.json: {err}"
        )),
    }
    let (messages, warnings) = migrate_extension_system(agent_dir, cwd);
    report.messages.extend(messages);
    report.deprecation_warnings = warnings;
    report
}

/// [`run_migrations`] for the default agent directory and the process cwd.
pub fn run_migrations_default() -> MigrationReport {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    run_migrations(&crate::paths::agent_dir_or_default(), &cwd)
}

fn read_json_object(path: &Path) -> Option<Map<String, Value>> {
    let raw = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str::<Value>(strip_bom(&raw)).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// Upstream `migrateAuthToAuthJson`: move `oauth.json` entries (as
/// `{ "type": "oauth", ... }`) and `settings.json` `apiKeys` (as
/// `{ "type": "api_key", "key": ... }`) into a new `auth.json`.
///
/// Skipped entirely when `auth.json` exists. `oauth.json` is renamed to
/// `oauth.json.migrated`; `apiKeys` is removed from `settings.json` under the
/// settings lock. Returns the migrated provider ids.
pub fn migrate_auth_to_auth_json(agent_dir: &Path) -> Vec<String> {
    let auth_path = agent_dir.join("auth.json");
    let oauth_path = agent_dir.join("oauth.json");
    let settings_path = agent_dir.join(crate::config::SETTINGS_FILE_NAME);

    if auth_path.exists() {
        return Vec::new();
    }

    let mut migrated = Map::new();
    let mut providers = Vec::new();

    if oauth_path.exists() {
        if let Some(oauth) = read_json_object(&oauth_path) {
            for (provider, credential) in oauth {
                let mut entry = Map::new();
                entry.insert("type".to_string(), Value::String("oauth".to_string()));
                if let Value::Object(fields) = credential {
                    entry.extend(fields);
                }
                migrated.insert(provider.clone(), Value::Object(entry));
                providers.push(provider);
            }
            let _ = std::fs::rename(&oauth_path, agent_dir.join("oauth.json.migrated"));
        }
    }

    if settings_path.exists() {
        let _ = with_settings_lock(&settings_path, || {
            let Some(mut settings) = read_json_object(&settings_path) else {
                return Ok(());
            };
            let Some(Value::Object(api_keys)) = settings.get("apiKeys").cloned() else {
                return Ok(());
            };
            for (provider, key) in api_keys {
                if let Value::String(key) = key {
                    if !migrated.contains_key(&provider) {
                        let mut entry = Map::new();
                        entry.insert("type".to_string(), Value::String("api_key".to_string()));
                        entry.insert("key".to_string(), Value::String(key));
                        migrated.insert(provider.clone(), Value::Object(entry));
                        providers.push(provider);
                    }
                }
            }
            settings.remove("apiKeys");
            let text = serde_json::to_string_pretty(&Value::Object(settings))?;
            std::fs::write(&settings_path, text)?;
            Ok(())
        });
    }

    if !migrated.is_empty() {
        if let Ok(text) = serde_json::to_string_pretty(&Value::Object(migrated)) {
            let _ = std::fs::create_dir_all(agent_dir);
            if write_private_file(&auth_path, &text).is_err() {
                return Vec::new();
            }
        }
    }

    providers
}

/// Create `path` with mode `0600` (Unix) and write `text`.
fn write_private_file(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(text.as_bytes())
}

/// Upstream `migrateCommandsToPrompts`: rename `<base>/commands` to
/// `<base>/prompts` when only the former exists. Returns the message to
/// print, if anything happened.
fn migrate_commands_to_prompts(base_dir: &Path, label: &str) -> Option<String> {
    let commands = base_dir.join("commands");
    let prompts = base_dir.join("prompts");
    if !commands.exists() || prompts.exists() {
        return None;
    }
    Some(match std::fs::rename(&commands, &prompts) {
        Ok(()) => format!("Migrated {label} commands/ → prompts/"),
        Err(err) => format!("Warning: Could not migrate {label} commands/ to prompts/: {err}"),
    })
}

/// Upstream `checkDeprecatedExtensionDirs`: `hooks/` always warns; `tools/`
/// warns only when it holds something other than the managed `fd` / `rg`
/// binaries and hidden files.
fn check_deprecated_extension_dirs(base_dir: &Path, label: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    if base_dir.join("hooks").exists() {
        warnings.push(format!(
            "{label} hooks/ directory found. Hooks have been renamed to extensions."
        ));
    }
    if let Ok(entries) = std::fs::read_dir(base_dir.join("tools")) {
        let custom = entries.filter_map(Result::ok).any(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            !matches!(lower.as_str(), "fd" | "rg" | "fd.exe" | "rg.exe") && !name.starts_with('.')
        });
        if custom {
            warnings.push(format!(
                "{label} tools/ directory contains custom tools. Custom tools have been merged into extensions."
            ));
        }
    }
    warnings
}

/// Upstream `migrateExtensionSystem`: returns `(messages, warnings)`.
pub fn migrate_extension_system(agent_dir: &Path, cwd: &Path) -> (Vec<String>, Vec<String>) {
    let project_dir = cwd.join(CONFIG_DIR_NAME);
    let messages = [
        migrate_commands_to_prompts(agent_dir, "Global"),
        migrate_commands_to_prompts(&project_dir, "Project"),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut warnings = check_deprecated_extension_dirs(agent_dir, "Global");
    warnings.extend(check_deprecated_extension_dirs(&project_dir, "Project"));
    (messages, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_api_keys_and_oauth_into_auth_json_once() {
        let temp = tempfile::TempDir::with_prefix("pi-migrate-auth-").expect("tempdir");
        let dir = temp.path();
        std::fs::write(
            dir.join("oauth.json"),
            r#"{"anthropic":{"access":"a","refresh":"r","expires":1}}"#,
        )
        .expect("oauth");
        std::fs::write(
            dir.join("settings.json"),
            r#"{"theme":"dark","apiKeys":{"openai":"sk-1","anthropic":"ignored"}}"#,
        )
        .expect("settings");

        let providers = migrate_auth_to_auth_json(dir);
        assert_eq!(
            providers,
            vec!["anthropic".to_string(), "openai".to_string()]
        );
        let auth: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("auth.json")).unwrap()).unwrap();
        assert_eq!(auth["anthropic"]["type"], "oauth");
        assert_eq!(auth["openai"]["key"], "sk-1");
        assert!(dir.join("oauth.json.migrated").exists());
        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).unwrap())
                .unwrap();
        assert!(settings.get("apiKeys").is_none());
        assert!(migrate_auth_to_auth_json(dir).is_empty());
    }

    #[test]
    fn renames_commands_and_warns_about_hooks() {
        let temp = tempfile::TempDir::with_prefix("pi-migrate-ext-").expect("tempdir");
        let agent = temp.path().join("agent");
        let cwd = temp.path().join("project");
        std::fs::create_dir_all(agent.join("commands")).unwrap();
        std::fs::create_dir_all(cwd.join(".pi/hooks")).unwrap();
        std::fs::create_dir_all(agent.join("tools")).unwrap();
        std::fs::write(agent.join("tools/rg"), "").unwrap();

        let (messages, warnings) = migrate_extension_system(&agent, &cwd);
        assert!(agent.join("prompts").exists());
        assert_eq!(
            messages,
            vec!["Migrated Global commands/ → prompts/".to_string()]
        );
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].starts_with("Project hooks/"));
    }
}
