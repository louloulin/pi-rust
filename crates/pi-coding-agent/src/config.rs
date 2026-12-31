//! Settings loader — the `settings.json` slices the TUI needs.
//!
//! Mirrors the merge rules in `packages/coding-agent/src/config.ts` and
//! `core/settings-manager.ts`: the user file (`~/.pi/agent/settings.json`)
//! is deep-merged with the project file (`.pi/settings.json`) and the
//! project wins key by key.
//!
//! Two slices are read:
//!
//! * the compaction settings (`compaction.reserveTokens`,
//!   `compaction.keepRecentTokens`, and the toggle `compaction.enabled`,
//!   also accepted as a top-level `autoCompact` boolean);
//! * the `/settings` UI slice — `theme`, `fullscreenCopyOnSelect`,
//!   `hideThinkingBlock`, `autocompleteMaxVisible` and `quietStartup` —
//!   loaded by [`load_ui_settings`];
//! * the provider-request retry budget (`retry.provider.maxRetries`,
//!   `retry.provider.maxRetryDelayMs`) loaded by
//!   [`load_provider_retry_policy`];
//! * the agent-level retry budget (`retry.enabled`, `retry.maxRetries`,
//!   `retry.baseDelayMs`, `retry.maxAgentDelayMs`) loaded by
//!   [`load_agent_retry_policy`].
//!
//! Writes go through [`save_user_setting`], which only ever touches the
//! **user** file: upstream's `setTheme` / `setAutoCompact` /
//! `setFullscreenCopyOnSelect` all write `globalSettings`
//! (`core/settings-manager.ts:790,849,1284`), never the project file.
//!
//! Malformed files and malformed values never abort a session: the loader
//! warns on stderr and falls back to the built-in default for the value it
//! could not read. The writer is stricter — it refuses to overwrite a file
//! it cannot parse, so a typo in `settings.json` costs the user a warning
//! instead of their configuration. Writes hold the `<file>.lock` directory
//! lock ([`crate::settings::with_settings_lock`]).
//!
//! # Project trust
//!
//! The project file is only read for a **trusted** project, like upstream
//! `SettingsManager.create(cwd, agentDir, { projectTrusted })`: an untrusted
//! repository must not choose the `externalEditor` that `Ctrl+G` runs, the
//! `packages` loaded as extensions, or anything else. [`ConfigSources::discover`]
//! therefore leaves [`ConfigSources::project`] empty unless
//! [`is_project_trusted`] says yes. `main` pins the answer once with
//! [`set_project_trusted`] (it alone knows `--approve` / `--no-approve`);
//! any other cwd is resolved lazily, non-interactively, and cached.
//!
//! The global-only keys ([`crate::settings::GLOBAL_ONLY_KEYS`]: `httpProxy`,
//! `permission`, `cacheWarming`, `defaultProjectTrust`, `deviceId`) are read
//! from the user file alone even when the project is trusted.
//!
//! Every layer is passed through [`crate::settings::migrate_settings`] as it
//! is read, so legacy keys (`queueMode`, `websockets`, the object form of
//! `skills`, `retry.maxDelayMs`) mean the same thing here as upstream.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::{Map, Value};

use pi_agent_core::{
    QueueMode, RetryPolicy as AgentRetryPolicy, ThinkingLevel, DEFAULT_MAX_AGENT_RETRY_DELAY_MS,
};
use pi_ai::ProviderRetryPolicy;
use pi_extensions::policy_rollout::CapabilityBaseline;

use crate::compaction::{CompactionSettings, DEFAULT_COMPACTION_SETTINGS};
use crate::paths;
use crate::settings::{QuietStartup, SettingsSnapshot};
use crate::thinking::DEFAULT_THINKING_LEVEL;
use crate::trust::DefaultProjectTrust;

/// Settings file name inside `~/.pi/agent` and `.pi`.
pub const SETTINGS_FILE_NAME: &str = "settings.json";

/// Default for `compaction.reserveTokens`.
pub const DEFAULT_RESERVE_TOKENS: u32 = DEFAULT_COMPACTION_SETTINGS.reserve_tokens;

/// Default for `compaction.keepRecentTokens`.
pub const DEFAULT_KEEP_RECENT_TOKENS: u32 = DEFAULT_COMPACTION_SETTINGS.keep_recent_tokens;

/// Default for the auto-compaction toggle.
pub const DEFAULT_AUTO_COMPACT: bool = DEFAULT_COMPACTION_SETTINGS.enabled;

/// Default for `fullscreenCopyOnSelect` — upstream `?? true`
/// (`core/settings-manager.ts:1280`).
pub const DEFAULT_FULLSCREEN_COPY_ON_SELECT: bool = true;

/// Upstream `FullscreenExitOutput` (`core/settings-manager.ts:50`): what an
/// interactive session leaves on the terminal when it exits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FullscreenExitOutput {
    /// `"transcript"` (the default): print the final transcript so the session
    /// stays in the terminal's scrollback.
    #[default]
    Transcript,
    /// `"resume-hint"`: restore the previous screen and print only the resume
    /// hint.
    ResumeHint,
}

impl FullscreenExitOutput {
    /// Parse the settings value. Upstream's getter is
    /// `this.settings.fullscreenExitOutput === "resume-hint" ? "resume-hint"
    /// : "transcript"` (`core/settings-manager.ts:1259`), so anything that is
    /// not the one known literal resolves to the default rather than failing.
    pub fn parse(value: &str) -> Self {
        if value == "resume-hint" {
            Self::ResumeHint
        } else {
            Self::Transcript
        }
    }

    /// The value written back to `settings.json`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Transcript => "transcript",
            Self::ResumeHint => "resume-hint",
        }
    }
}

/// Default for `fullscreenExitOutput` — upstream `?? "transcript"`
/// (`core/settings-manager.ts:1259`).
pub const DEFAULT_FULLSCREEN_EXIT_OUTPUT: FullscreenExitOutput = FullscreenExitOutput::Transcript;

/// Default for `hideThinkingBlock` — upstream `?? false`
/// (`core/settings-manager.ts:961`), so reasoning is visible unless the
/// reader asks for it to be collapsed.
pub const DEFAULT_HIDE_THINKING_BLOCK: bool = false;

/// Default for `autocompleteMaxVisible` — upstream `?? 5`
/// (`core/settings-manager.ts:1383`). The value is a *number*, not a
/// string: the editor's setter clamps it to 3..=20.
pub const DEFAULT_AUTOCOMPLETE_MAX_VISIBLE: usize =
    pi_tui::editor::DEFAULT_AUTOCOMPLETE_MAX_VISIBLE;

/// Default for `quietStartup` — upstream `?? false`, i.e. the startup header
/// is shown unless the user silences it.
pub const DEFAULT_QUIET_STARTUP: bool = false;

/// Default for `retry.provider.maxRetryDelayMs` — upstream
/// `DEFAULT_MAX_RETRY_DELAY_MS`: a server-requested delay above this fails
/// the request instead of sleeping.
pub const DEFAULT_PROVIDER_MAX_RETRY_DELAY_MS: u64 = 60_000;

/// Default for `retry.provider.maxRetries` — upstream leaves it undefined,
/// and `retryProviderRequest` then retries nothing (the agent-level retry is
/// what retries by default in the TypeScript build).
pub const DEFAULT_PROVIDER_MAX_RETRIES: u32 = 0;

/// Locations the config loader reads from. Mirrors the precedence in the
/// TS implementation: CLI flags > project settings > user settings > defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigSources {
    /// User settings file (`~/.pi/agent/settings.json`).
    pub user: Option<PathBuf>,
    /// Project settings file (`.pi/settings.json`).
    pub project: Option<PathBuf>,
}

impl ConfigSources {
    /// Default locations for `cwd`: `~/.pi/agent/settings.json`, plus
    /// `<cwd>/.pi/settings.json` **only when the project is trusted**
    /// ([`is_project_trusted`]).
    ///
    /// The user file is skipped when no home directory is known.
    pub fn discover(cwd: &Path) -> Self {
        Self::discover_with_trust(cwd, is_project_trusted(cwd))
    }

    /// Default locations for `cwd` with an explicit trust answer. Use this
    /// when the caller already resolved trust for `cwd`.
    pub fn discover_with_trust(cwd: &Path, project_trusted: bool) -> Self {
        Self {
            user: paths::agent_dir().map(|dir| dir.join(SETTINGS_FILE_NAME)),
            project: project_trusted.then(|| Self::project_settings_path(cwd)),
        }
    }

    /// `<cwd>/.pi/settings.json`, whether or not it is trusted. For display
    /// and diagnostics only — never read it without a trust decision.
    pub fn project_settings_path(cwd: &Path) -> PathBuf {
        cwd.join(paths::CONFIG_DIR_NAME).join(SETTINGS_FILE_NAME)
    }

    /// The user (global) file only: what a global-only key is read from.
    pub fn user_only(&self) -> Self {
        Self {
            user: self.user.clone(),
            project: None,
        }
    }
}

/// Canonical cwd → project-trusted, for this process.
fn project_trust_registry() -> &'static Mutex<HashMap<PathBuf, bool>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn trust_key(cwd: &Path) -> PathBuf {
    paths::canonicalize(&paths::absolute(cwd))
}

/// Pin the project-trust answer for `cwd` for the rest of the process.
///
/// `main` calls this once with the result of
/// [`resolve_cli_project_trust`](crate::resource_loader::resolve_cli_project_trust),
/// which is the only place `--approve` / `--no-approve` are known. A later
/// call replaces the answer (a session-scoped trust change).
pub fn set_project_trusted(cwd: &Path, trusted: bool) {
    project_trust_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(trust_key(cwd), trusted);
}

/// Whether the project settings of `cwd` may be read.
///
/// The answer pinned by [`set_project_trusted`] wins. Otherwise trust is
/// resolved without a prompt and without CLI flags
/// ([`crate::trust::resolve_project_trusted`]: no trust surface → trusted,
/// `PI_WORKSPACE_TRUST`, `defaultProjectTrust: "always"`, a digest-bound
/// saved decision, else untrusted) and cached for the process.
pub fn is_project_trusted(cwd: &Path) -> bool {
    let key = trust_key(cwd);
    if let Some(trusted) = project_trust_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
    {
        return *trusted;
    }
    let agent_dir = paths::agent_dir_or_default();
    let default_trust = load_default_project_trust(Some(&agent_dir.join(SETTINGS_FILE_NAME)));
    let trusted = crate::trust::resolve_project_trusted(
        cwd,
        &crate::trust::ProjectTrustStore::new(&agent_dir),
        None,
        default_trust,
    );
    project_trust_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entry(key)
        .or_insert(trusted);
    trusted
}

/// `defaultProjectTrust` from the **user** settings file (upstream
/// `getDefaultProjectTrust`, global only). The deprecated pi-rust
/// `trustAllWorkspaces: true` maps to [`DefaultProjectTrust::Always`] when
/// `defaultProjectTrust` is absent.
pub fn load_default_project_trust(user_settings: Option<&Path>) -> DefaultProjectTrust {
    let global = user_settings
        .and_then(|path| crate::settings::read_settings_layer(path).ok().flatten())
        .unwrap_or_default();
    if !global.contains_key("defaultProjectTrust")
        && matches!(global.get("trustAllWorkspaces"), Some(Value::Bool(true)))
    {
        warn_once_trust_all_workspaces();
    }
    crate::settings::default_project_trust_from(&global)
}

fn warn_once_trust_all_workspaces() {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        warn("trustAllWorkspaces is deprecated; use \"defaultProjectTrust\": \"always\"");
    }
}

/// Load every settings layer once (upstream `SettingsManager.create`).
///
/// Prefer this over repeated single-key loaders when a caller needs several
/// values: the files are read and migrated once and problems are collected in
/// [`SettingsSnapshot::diagnostics`] instead of printed.
pub fn load_settings(sources: &ConfigSources) -> SettingsSnapshot {
    SettingsSnapshot::load(sources)
}

/// [`load_settings`] for the discovered (trust-aware) locations of the
/// process cwd.
pub fn load_settings_default() -> SettingsSnapshot {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_settings(&ConfigSources::discover(&cwd))
}

/// Load the compaction settings from the default locations under the
/// current working directory.
pub fn load_compaction_settings_default() -> CompactionSettings {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_compaction_settings(&ConfigSources::discover(&cwd))
}

/// The `/settings` UI slice: the keys upstream's settings selector exposes
/// that already have a live or next-launch effect in this build.
///
/// All five are read while the interactive session is constructed
/// (`interactive-mode.ts:536,556,557,573,574` for the first four and
/// `:859` for `quietStartup`), so a hand-written `settings.json` is in
/// effect on the **first frame** rather than only after `/settings` or
/// `/reload`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiSettings {
    /// `theme` — the explicit theme choice, `None` when the user never
    /// picked one (the App keeps its built-in default).
    pub theme: Option<String>,
    /// `fullscreenCopyOnSelect`.
    pub fullscreen_copy_on_select: bool,
    /// `fullscreenExitOutput` — what the driver leaves on the terminal when
    /// the interactive session exits.
    pub fullscreen_exit_output: FullscreenExitOutput,
    /// `hideThinkingBlock` — collapse thinking blocks in assistant messages.
    pub hide_thinking_block: bool,
    /// `autocompleteMaxVisible` — dropdown height in rows. Stored raw; the
    /// editor clamps it to
    /// [`MIN_AUTOCOMPLETE_MAX_VISIBLE`](pi_tui::editor::MIN_AUTOCOMPLETE_MAX_VISIBLE)..=[`MAX_AUTOCOMPLETE_MAX_VISIBLE`](pi_tui::editor::MAX_AUTOCOMPLETE_MAX_VISIBLE).
    pub autocomplete_max_visible: usize,
    /// `quietStartup` — `true` only for the `true` value (hide all startup
    /// output). `"header"` reads as `false` here; see
    /// [`UiSettings::quiet_startup_mode`].
    pub quiet_startup: bool,
    /// `quietStartup` as upstream's tri-state (`false` / `"header"` /
    /// `true`).
    pub quiet_startup_mode: QuietStartup,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            theme: None,
            fullscreen_copy_on_select: DEFAULT_FULLSCREEN_COPY_ON_SELECT,
            fullscreen_exit_output: DEFAULT_FULLSCREEN_EXIT_OUTPUT,
            hide_thinking_block: DEFAULT_HIDE_THINKING_BLOCK,
            autocomplete_max_visible: DEFAULT_AUTOCOMPLETE_MAX_VISIBLE,
            quiet_startup: DEFAULT_QUIET_STARTUP,
            quiet_startup_mode: QuietStartup::Off,
        }
    }
}

/// Load the UI slice from the default locations under the current working
/// directory.
pub fn load_ui_settings_default() -> UiSettings {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_ui_settings(&ConfigSources::discover(&cwd))
}

/// Load the UI slice from `sources`, project over user.
pub fn load_ui_settings(sources: &ConfigSources) -> UiSettings {
    let merged = merged_settings(sources);
    UiSettings {
        theme: read_theme(&merged),
        fullscreen_copy_on_select: read_bool(
            &merged,
            "fullscreenCopyOnSelect",
            DEFAULT_FULLSCREEN_COPY_ON_SELECT,
        ),
        fullscreen_exit_output: read_fullscreen_exit_output(&merged),
        hide_thinking_block: read_bool(&merged, "hideThinkingBlock", DEFAULT_HIDE_THINKING_BLOCK),
        autocomplete_max_visible: read_autocomplete_max_visible(&merged),
        quiet_startup: read_quiet_startup(&merged) == QuietStartup::All,
        quiet_startup_mode: read_quiet_startup(&merged),
    }
}

/// `quietStartup`: `true`, `"header"` or `false`; anything else warns and
/// reads as `false` (upstream `getQuietStartup`).
fn read_quiet_startup(merged: &Map<String, Value>) -> QuietStartup {
    let value = merged.get("quietStartup");
    match value {
        None | Some(Value::Bool(_)) => {}
        Some(Value::String(text)) if text == "header" => {}
        Some(other) => warn(&format!(
            "quietStartup must be true, false or \"header\" (got {}); using false",
            json_kind(other)
        )),
    }
    QuietStartup::from_value(value)
}

/// `quietStartup` tri-state from the discovered locations.
pub fn load_quiet_startup_mode_default() -> QuietStartup {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_ui_settings(&ConfigSources::discover(&cwd)).quiet_startup_mode
}

/// Load the UI slice from the default locations under the current working
/// directory.
pub fn load_quiet_startup_default() -> bool {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_ui_settings(&ConfigSources::discover(&cwd)).quiet_startup
}

/// Read the top-level `autocompleteMaxVisible` number setting, warning on a
/// malformed value.
///
/// Upstream's getter returns the raw stored number
/// (`core/settings-manager.ts:1383`) and the `Math.max(3, Math.min(20, …))`
/// clamp lives in the setter. This loader follows the same split: the value
/// is read and validated here, and the clamp happens where it is applied
/// ([`Editor::set_autocomplete_max_visible`](pi_tui::editor::Editor::set_autocomplete_max_visible)),
/// so a hand-written `100` lands on 20 exactly as it does upstream.
fn read_autocomplete_max_visible(merged: &Map<String, Value>) -> usize {
    match merged.get("autocompleteMaxVisible") {
        None => DEFAULT_AUTOCOMPLETE_MAX_VISIBLE,
        Some(Value::Number(number)) => match number.as_u64() {
            Some(rows) => rows as usize,
            None => {
                warn(&format!(
                    "autocompleteMaxVisible must be a non-negative integer (got {number}); using {DEFAULT_AUTOCOMPLETE_MAX_VISIBLE}"
                ));
                DEFAULT_AUTOCOMPLETE_MAX_VISIBLE
            }
        },
        Some(other) => {
            warn(&format!(
                "autocompleteMaxVisible must be a number (got {}); using {DEFAULT_AUTOCOMPLETE_MAX_VISIBLE}",
                json_kind(other)
            ));
            DEFAULT_AUTOCOMPLETE_MAX_VISIBLE
        }
    }
}

/// The command `app.editor.external` (`Ctrl+G`) launches.
///
/// Upstream reads `externalEditor` from `settings.json` inside
/// `SettingsManager.getExternalEditorCommand`
/// (`core/settings-manager.ts:969-979`) and falls back to `VISUAL`, then
/// `EDITOR`, then a platform default (`nano` / `notepad`). The environment
/// half of that chain lives here rather than in
/// [`crate::external_editor`] so the resolver stays a pure function of its
/// arguments.
///
/// A malformed (non-string) value warns and falls through to the environment
/// instead of silently disabling the chord.
pub fn load_external_editor_command(sources: &ConfigSources) -> String {
    let merged = merged_settings(sources);
    let configured = match merged.get("externalEditor") {
        None => None,
        Some(Value::String(command)) => Some(command.as_str()),
        Some(other) => {
            warn(&format!(
                "externalEditor must be a string (got {}); falling back to VISUAL/EDITOR",
                json_kind(other)
            ));
            None
        }
    };
    let visual = std::env::var("VISUAL").ok();
    let editor = std::env::var("EDITOR").ok();
    crate::external_editor::resolve_command(
        configured,
        visual.as_deref(),
        editor.as_deref(),
        cfg!(windows),
    )
}

/// Read the top-level `theme` string setting, warning on a malformed value.
fn read_theme(merged: &Map<String, Value>) -> Option<String> {
    match merged.get("theme") {
        None => None,
        Some(Value::String(theme)) if !theme.is_empty() => Some(theme.clone()),
        Some(other) => {
            warn(&format!(
                "theme must be a non-empty string (got {}); using the built-in default",
                json_kind(other)
            ));
            None
        }
    }
}

/// Load `defaultThinkingLevel` — the level a fresh session starts at.
///
/// Upstream writes the key from `setDefaultThinkingLevel`
/// (`core/settings-manager.ts:792`) and reads it back while constructing an
/// `AgentSession`. Malformed values warn and fall back to
/// [`DEFAULT_THINKING_LEVEL`].
pub fn load_default_thinking_level(sources: &ConfigSources) -> ThinkingLevel {
    read_thinking_level(&merged_settings(sources), "defaultThinkingLevel")
}

/// Load the default thinking level from the discovered settings locations.
pub fn load_default_thinking_level_default() -> ThinkingLevel {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_default_thinking_level(&ConfigSources::discover(&cwd))
}

/// The saved default model as `(provider_id, model_id)`.
///
/// Upstream keeps the two halves in separate keys (`defaultProvider` /
/// `defaultModel`, `settings-manager.ts:730-733`) and only ever uses them
/// together — `main.ts:491` guards with `savedProvider && savedModelId`, so a
/// half-written pair is ignored rather than guessed at.
pub fn load_default_model(sources: &ConfigSources) -> Option<(String, String)> {
    let merged = merged_settings(sources);
    let provider = read_non_empty_string(&merged, "defaultProvider")?;
    let model = read_non_empty_string(&merged, "defaultModel")?;
    Some((provider, model))
}

/// The saved default model from the discovered settings locations.
pub fn load_default_model_default() -> Option<(String, String)> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_default_model(&ConfigSources::discover(&cwd))
}

/// Resolve the permission profile for the session.
///
/// A **pi-rust** setting: upstream pi has no `permission` key, no
/// `--yolo` flag and no approval dialog. The key lives at the top level of
/// the user's `settings.json` and is **global only**: a project file that
/// could switch approval off would be a repository granting itself `yolo`.
///
/// An absent or unknown value resolves to the conservative default rather
/// than the most permissive mode — a stale `settings.json` never opens a tool
/// it shouldn't.
pub fn load_permission_mode(sources: &ConfigSources) -> crate::tool_permission::PermissionMode {
    use crate::tool_permission::PermissionMode;
    let merged = merged_settings(&sources.user_only());
    let Some(raw) = merged.get("permission") else {
        return PermissionMode::Default;
    };
    let Some(value) = raw.as_str() else {
        warn(&format!(
            "permission must be a string (got {raw}); using default"
        ));
        return PermissionMode::Default;
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "default" => PermissionMode::Default,
        "yolo" | "always" | "allow-all" => PermissionMode::Yolo,
        _ => {
            warn(&format!(
                "permission mode `{value}` is not recognised; using default"
            ));
            PermissionMode::Default
        }
    }
}

/// Resolved permission profile from the discovered settings locations.
pub fn load_permission_mode_default() -> crate::tool_permission::PermissionMode {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_permission_mode(&ConfigSources::discover(&cwd))
}

/// Persist `mode` as the user's `permission` setting.
///
/// The write half of [`load_permission_mode`], used by `/permission` so a
/// mode chosen mid-session survives the next start. Returns the file it
/// wrote.
pub fn save_permission_mode(
    sources: &ConfigSources,
    mode: crate::tool_permission::PermissionMode,
) -> anyhow::Result<PathBuf> {
    save_user_setting(
        sources,
        "permission",
        Value::String(mode.as_str().to_string()),
    )
}

/// The capability-rollout stage, from `extensionPolicy.policyRollout`.
///
/// pi-rust only. The key used to live under `extensions`, which upstream
/// defines as `string[]` (extension paths); the object form is still read,
/// with a deprecation warning, when `extensionPolicy` is absent.
///
/// Deliberately one key, not an object: the stage is the only thing an
/// operator moves during the migration, and the baseline is a file
/// (see [`load_extension_capability_baseline`]) rather than an inline
/// blob nobody would ever hand-edit.
///
/// An absent or unrecognised value resolves to
/// [`RolloutStage::ReportOnly`] — measure, refuse nothing. A typo in
/// `settings.json` must not be the thing that tightens enforcement.
pub fn load_extension_policy_rollout(
    sources: &ConfigSources,
) -> pi_extensions::policy_rollout::RolloutStage {
    use pi_extensions::policy_rollout::RolloutStage;
    let merged = merged_settings(sources);
    let Some((section, raw)) = extension_policy_value(&merged, "policyRollout") else {
        return RolloutStage::ReportOnly;
    };
    let Some(value) = raw.as_str() else {
        warn(&format!(
            "{section}.policyRollout must be a string (got {raw}); using report-only"
        ));
        return RolloutStage::ReportOnly;
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "report-only" | "report_only" | "reportonly" => RolloutStage::ReportOnly,
        "baseline" => RolloutStage::Baseline,
        "enforce" => RolloutStage::Enforce,
        _ => {
            warn(&format!(
                "{section}.policyRollout `{value}` is not recognised; using report-only"
            ));
            RolloutStage::ReportOnly
        }
    }
}

/// The committed capability baseline, from
/// `extensionPolicy.capabilityBaseline` (legacy: `extensions.capabilityBaseline`).
///
/// A *path*, resolved against the project file's own directory when it
/// is relative: a baseline that records what extensions do in this
/// project means nothing in another checkout.
///
/// An unreadable or malformed baseline is a warning, not a startup
/// failure — and it resolves to the empty baseline, which under
/// `enforce` refuses nothing (see `PolicyRollout::admit`). That is the
/// right direction for a missing file: a typo in a path must not take
/// every extension in the workspace offline.
pub fn load_extension_capability_baseline(sources: &ConfigSources) -> CapabilityBaseline {
    let merged = merged_settings(sources);
    let Some((section, raw)) = extension_policy_value(&merged, "capabilityBaseline") else {
        return CapabilityBaseline::empty();
    };
    let Some(value) = raw.as_str() else {
        warn(&format!(
            "{section}.capabilityBaseline must be a path string (got {raw}); no baseline"
        ));
        return CapabilityBaseline::empty();
    };
    let path = resolve_relative_to_project(sources, value);
    match CapabilityBaseline::load_file(&path) {
        Ok(baseline) => baseline,
        Err(err) => {
            warn(&format!(
                "extension capability baseline: {err}; continuing without one (enforce will refuse nothing)"
            ));
            CapabilityBaseline::empty()
        }
    }
}

/// Find a pi-rust extension-policy key: `extensionPolicy.<key>` first, then
/// the deprecated object form `extensions.<key>` (warned once). Returns the
/// section it came from, for messages.
fn extension_policy_value<'a>(
    merged: &'a Map<String, Value>,
    key: &str,
) -> Option<(&'static str, &'a Value)> {
    if let Some(policy) = merged.get("extensionPolicy").and_then(Value::as_object) {
        return policy.get(key).map(|value| ("extensionPolicy", value));
    }
    let value = merged
        .get("extensions")
        .and_then(Value::as_object)?
        .get(key)?;
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        warn(
            "the object form of \"extensions\" is deprecated (upstream uses \"extensions\" for a \
             list of extension paths); move policyRollout / capabilityBaseline under \"extensionPolicy\"",
        );
    }
    Some(("extensions", value))
}

/// `extensions` as upstream's `string[]` of extension paths (upstream
/// `getExtensionPaths`). The legacy pi-rust object form yields nothing.
pub fn load_extension_paths(sources: &ConfigSources) -> Vec<String> {
    SettingsSnapshot::load(sources).extension_paths()
}

/// A relative baseline path is relative to the file that named it, not
/// to the process cwd — the two differ whenever pi is started from a
/// subdirectory, and a baseline that silently resolves elsewhere is
/// worse than one that does not resolve at all.
fn resolve_relative_to_project(sources: &ConfigSources, value: &str) -> PathBuf {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        return path;
    }
    match sources.project.as_ref().and_then(|p| p.parent()) {
        Some(dir) => dir.join(path),
        None => path,
    }
}

/// Resolved capability-rollout stage from the discovered locations.
pub fn load_extension_policy_rollout_default() -> pi_extensions::policy_rollout::RolloutStage {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_extension_policy_rollout(&ConfigSources::discover(&cwd))
}

/// Trigger mode for the `Update Available` banner.
///
/// Mirrors upstream `settings.packageUpdateCheck`
/// (`packages/coding-agent/src/settings-manager.ts:511-520`). An absent or
/// unknown value resolves to `OnStartup`, matching the upstream default —
/// a stale `settings.json` never silently disables a release notification.
pub(crate) fn load_package_update_check(
    sources: &ConfigSources,
) -> crate::interactive::interactive_loop::PackageUpdateCheck {
    use crate::interactive::interactive_loop::PackageUpdateCheck;
    let merged = merged_settings(sources);
    let Some(raw) = merged.get("packageUpdateCheck") else {
        return PackageUpdateCheck::OnStartup;
    };
    let Some(value) = raw.as_str() else {
        warn(&format!(
            "packageUpdateCheck must be a string (got {raw}); using on-startup"
        ));
        return PackageUpdateCheck::OnStartup;
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "off" | "disabled" | "never" => PackageUpdateCheck::Off,
        // Default + every other literal falls through. The upstream list
        // grows over time; rather than refuse unknown values we treat them
        // as "yes, check" so a stale `settings.json` never silently hides
        // an upgrade.
        _ => PackageUpdateCheck::OnStartup,
    }
}

/// Resolved package-update trigger mode from the discovered settings.
pub(crate) fn load_package_update_check_default(
) -> crate::interactive::interactive_loop::PackageUpdateCheck {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_package_update_check(&ConfigSources::discover(&cwd))
}

/// One `settings.packages[]` entry.
///
/// Upstream accepts two shapes (`settings-manager.ts`'s package source
/// union): a bare string, or `{ source, autoload }`. Reading only the
/// string form is how `pi-web-access` vanishes from a `settings.json`
/// that plainly asks for it — the entry is present, valid, and skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageSetting {
    /// The source spec: `npm:pkg`, a `git:` / `https:` URL, or a path.
    pub source: String,
    /// Whether the package's resources are enabled. Only the object form
    /// can turn this off; a bare string is always enabled.
    pub autoload: bool,
}

/// Extra packages the user wants installed on every start.
///
/// Mirrors upstream `settings.packages[]`
/// (`packages/coding-agent/src/settings-manager.ts:131` plus
/// `core/resource-loader.ts`): a list of `<name>[@<version>]` specs the
/// driver installs at boot — the ones that aren't already on disk are
/// fetched exactly the way `pi install <pkg>` would. Reinstalls are
/// idempotent, matching `applyResourceLoaderSettings` upstream.
///
/// Unknown / malformed entries are reported and dropped (rather than
/// refused outright) — a stale `settings.json` never blocks startup.
pub fn load_packages(sources: &ConfigSources) -> Vec<PackageSetting> {
    let merged = merged_settings(sources);
    let Some(raw) = merged.get("packages") else {
        return Vec::new();
    };
    let Some(arr) = raw.as_array() else {
        warn(&format!(
            "packages must be an array of strings or objects (got {raw}); ignoring"
        ));
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        // A bare string is the shorthand for `{ source, autoload: true }`.
        let (source, autoload) = match entry {
            Value::String(spec) => (spec.as_str(), true),
            Value::Object(map) => {
                let Some(Value::String(spec)) = map.get("source") else {
                    warn(&format!(
                        "packages[] object entries need a string `source` (got {entry}); dropping"
                    ));
                    continue;
                };
                let autoload = match map.get("autoload") {
                    None | Some(Value::Bool(true)) => true,
                    Some(Value::Bool(false)) => false,
                    Some(other) => {
                        warn(&format!(
                            "packages[].autoload must be a boolean (got {other}); treating as true"
                        ));
                        true
                    }
                };
                (spec.as_str(), autoload)
            }
            other => {
                warn(&format!(
                    "packages[] entries must be strings or objects (got {other}); dropping"
                ));
                continue;
            }
        };
        let trimmed = source.trim();
        if trimmed.is_empty() {
            continue;
        }
        out.push(PackageSetting {
            source: trimmed.to_string(),
            autoload,
        });
    }
    out
}

/// Resolved package list from the discovered settings locations.
pub fn load_packages_default() -> Vec<PackageSetting> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_packages(&ConfigSources::discover(&cwd))
}

/// The thinking level to apply when `model` becomes the active model.
///
/// Mirrors upstream `_getThinkingLevelForModelSwitch`
/// (`core/agent-session.ts:1871-1883`), which is what `setModel` calls before
/// re-publishing the level: a `modelThinkingLevels["provider/modelId"]` entry
/// wins, then the global `defaultThinkingLevel`, and the session's own
/// current level is the last resort. A malformed per-model entry is reported
/// and skipped rather than silently read as the default — the key names both
/// the model and the offending value, which is the whole point of a warning.
pub fn thinking_level_for_model_switch(
    sources: &ConfigSources,
    provider: &str,
    model_id: &str,
    current: ThinkingLevel,
) -> ThinkingLevel {
    let merged = merged_settings(sources);
    if let Some(entries) = merged.get("modelThinkingLevels").and_then(Value::as_object) {
        let key = format!("{provider}/{model_id}");
        if let Some(value) = entries.get(&key) {
            if let Some(level) = value
                .as_str()
                .and_then(|raw| raw.parse::<ThinkingLevel>().ok())
            {
                return level;
            }
            warn(&format!(
                "modelThinkingLevels[{key:?}] must be one of {}; ignoring it",
                crate::thinking::available_levels_list()
            ));
        }
    }
    merged
        .get("defaultThinkingLevel")
        .and_then(Value::as_str)
        .and_then(|raw| raw.parse::<ThinkingLevel>().ok())
        .unwrap_or(current)
}

/// The thinking level the binary starts `model` on, read from the discovered
/// settings locations.
///
/// Same ladder as [`thinking_level_for_model_switch`], with the global default
/// as the starting point: a fresh process has no session level to carry over.
/// `--thinking` is resolved by the caller, ahead of this.
pub fn thinking_level_for_model_default(provider: &str, model_id: &str) -> ThinkingLevel {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let sources = ConfigSources::discover(&cwd);
    let fallback = load_default_thinking_level(&sources);
    thinking_level_for_model_switch(&sources, provider, model_id, fallback)
}

/// A trimmed, non-empty string setting, or `None` when absent/blank/not a
/// string. Blank values behave like absent ones: every consumer would treat
/// them as "not configured" anyway.
fn read_non_empty_string(merged: &Map<String, Value>, key: &str) -> Option<String> {
    let raw = merged.get(key)?.as_str()?.trim();
    if raw.is_empty() {
        None
    } else {
        Some(raw.to_string())
    }
}

/// Load `httpProxy` — the proxy URL Pi-managed HTTP clients route through.
///
/// Upstream reads it from the global settings and hands it to
/// `applyHttpProxySettings` (`main.ts:583`, `core/http-dispatcher.ts:45-50`),
/// which folds it into `HTTP_PROXY` / `HTTPS_PROXY` only when those are unset.
/// A malformed value is left to the HTTP client to reject rather than being
/// dropped here: the warning names the offending string, which is more useful
/// than silence.
///
/// Global only (upstream reads `getGlobalSettings().httpProxy` from a
/// bootstrap manager created with `projectTrusted: false`).
pub fn load_http_proxy(sources: &ConfigSources) -> Option<String> {
    read_non_empty_string(&merged_settings(&sources.user_only()), "httpProxy")
}

/// `cacheWarming`, global only because warming costs money (upstream
/// `getCacheWarmingMode`).
pub fn load_cache_warming(sources: &ConfigSources) -> crate::settings::CacheWarmingMode {
    SettingsSnapshot::load(&sources.user_only()).cache_warming()
}

/// The stable installation id (upstream `getOrCreateDeviceId`), created in
/// the **user** file on first use. Project settings are never consulted, so
/// a committed project file cannot give every clone the same id.
pub fn get_or_create_device_id(sources: &ConfigSources) -> anyhow::Result<String> {
    if let Some(id) = SettingsSnapshot::load(&sources.user_only()).device_id() {
        return Ok(id);
    }
    let id = uuid::Uuid::new_v4().to_string();
    save_user_setting(sources, "deviceId", Value::String(id.clone()))?;
    Ok(id)
}

/// The proxy URL from the discovered settings locations.
pub fn load_http_proxy_default() -> Option<String> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_http_proxy(&ConfigSources::discover(&cwd))
}

/// `httpIdleTimeoutMs` from the discovered settings locations; a malformed
/// value warns and keeps the default.
pub fn load_http_idle_timeout_ms_default() -> u64 {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_settings(&ConfigSources::discover(&cwd))
        .http_idle_timeout_ms()
        .unwrap_or_else(|err| {
            eprintln!("pi: {err}; using the default");
            crate::settings::DEFAULT_HTTP_IDLE_TIMEOUT_MS
        })
}

/// `enableInstallTelemetry` from the discovered settings locations; gates the
/// provider attribution headers (`pi_ai::http::provider_attribution_headers`).
pub fn load_enable_install_telemetry_default() -> bool {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_settings(&ConfigSources::discover(&cwd)).enable_install_telemetry()
}

/// `thinkingBudgets` from the discovered settings locations, as the
/// provider-layer type.
pub fn load_thinking_budgets_default() -> Option<pi_ai::ThinkingBudgets> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let budgets = load_settings(&ConfigSources::discover(&cwd)).thinking_budgets()?;
    let narrow = |value: Option<u64>| value.and_then(|raw| u32::try_from(raw).ok());
    Some(pi_ai::ThinkingBudgets {
        minimal: narrow(budgets.minimal),
        low: narrow(budgets.low),
        medium: narrow(budgets.medium),
        high: narrow(budgets.high),
    })
}

/// Read a thinking-level string setting, warning on a malformed value.
fn read_thinking_level(merged: &Map<String, Value>, key: &str) -> ThinkingLevel {
    match merged.get(key) {
        None => DEFAULT_THINKING_LEVEL,
        Some(Value::String(raw)) => match raw.parse::<ThinkingLevel>() {
            Ok(level) => level,
            Err(_) => {
                warn(&format!(
                    "{key} must be one of {} (got {raw:?}); using {}",
                    crate::thinking::available_levels_list(),
                    DEFAULT_THINKING_LEVEL.as_str()
                ));
                DEFAULT_THINKING_LEVEL
            }
        },
        Some(other) => {
            warn(&format!(
                "{key} must be a thinking level string (got {}); using {}",
                json_kind(other),
                DEFAULT_THINKING_LEVEL.as_str()
            ));
            DEFAULT_THINKING_LEVEL
        }
    }
}

/// Persist the session default thinking level (`defaultThinkingLevel`),
/// mirroring upstream's `setDefaultThinkingLevel`
/// (`core/settings-manager.ts:792`). Only the user file is touched.
pub fn save_default_thinking_level(
    sources: &ConfigSources,
    level: ThinkingLevel,
) -> anyhow::Result<PathBuf> {
    save_user_setting(
        sources,
        "defaultThinkingLevel",
        Value::String(level.as_str().to_string()),
    )
}

/// The `enabledModels` key: the model scope the `Ctrl+P` cycle walks.
///
/// Upstream reads it through `SettingsManager.getEnabledModels`
/// (`core/settings-manager.ts:1315`) and resolves the patterns against the
/// catalog in `resolveModelScopeFromModels`
/// (`core/model-resolver.ts:281`). The list the `/scoped-models` panel writes
/// is always a list of literal `provider/modelId` ids, which is the form this
/// loader accepts; a glob pattern (`provider/*`, `*sonnet*`) or a
/// `:thinkingLevel` suffix resolves to nothing here and is reported by the
/// panel as an unavailable row rather than silently dropped.
///
/// A malformed value (not an array of strings) warns and returns `None` —
/// "no scope", i.e. every model, which is also upstream's behaviour when the
/// key is absent.
pub fn load_enabled_models(sources: &ConfigSources) -> Option<Vec<String>> {
    let merged = merged_settings(sources);
    match merged.get("enabledModels") {
        None => None,
        Some(Value::Array(entries)) => {
            let mut ids = Vec::with_capacity(entries.len());
            for entry in entries {
                match entry {
                    Value::String(id) => ids.push(id.clone()),
                    other => warn(&format!(
                        "enabledModels entries must be strings (got {}); skipping that entry",
                        json_kind(other)
                    )),
                }
            }
            if ids.is_empty() {
                // Upstream treats `[]` as "no scope" too (`getEnabledModels`
                // returns `[]`, and `!enabledModels?.length` short-circuits).
                warn("enabledModels is empty; every model stays in scope");
                None
            } else {
                Some(ids)
            }
        }
        Some(other) => {
            warn(&format!(
                "enabledModels must be an array of \"provider/modelId\" strings (got {}); ignoring it",
                json_kind(other)
            ));
            None
        }
    }
}

/// Write (or remove) the `enabledModels` key, mirroring upstream's
/// `setEnabledModels` (`core/settings-manager.ts:1324`).
///
/// `None` deletes the key, exactly as `setEnabledModels(undefined)` does: the
/// key disappears from the JSON document instead of becoming `null`, so a
/// reader that cannot tell `null` from "explicitly all" still sees "no
/// scope". Only the user file is touched, and every other key survives.
pub fn save_enabled_models(
    sources: &ConfigSources,
    patterns: Option<&[String]>,
) -> anyhow::Result<PathBuf> {
    match patterns {
        Some(patterns) => save_user_setting(
            sources,
            "enabledModels",
            Value::Array(patterns.iter().cloned().map(Value::String).collect()),
        ),
        None => remove_user_setting(sources, "enabledModels"),
    }
}

/// Read a top-level boolean setting, warning on a malformed value.
/// Load `fullscreenExitOutput` from the default locations under the current
/// working directory.
///
/// Read by `main.rs` while it builds [`InteractiveOptions`](crate::interactive)
/// so the exit path knows what to print before the first frame is drawn.
pub fn load_fullscreen_exit_output_default() -> FullscreenExitOutput {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_ui_settings(&ConfigSources::discover(&cwd)).fullscreen_exit_output
}

/// `fullscreenExitOutput`: a string key whose only two values upstream
/// accepts; an unknown literal or a non-string warns and keeps the default
/// rather than failing the launch.
fn read_fullscreen_exit_output(merged: &Map<String, Value>) -> FullscreenExitOutput {
    match merged.get("fullscreenExitOutput") {
        None => DEFAULT_FULLSCREEN_EXIT_OUTPUT,
        Some(Value::String(value)) => {
            let parsed = FullscreenExitOutput::parse(value);
            if parsed.as_str() != value {
                warn(&format!(
                    "fullscreenExitOutput must be \"transcript\" or \"resume-hint\" (got {value:?}); using {}",
                    DEFAULT_FULLSCREEN_EXIT_OUTPUT.as_str()
                ));
                return DEFAULT_FULLSCREEN_EXIT_OUTPUT;
            }
            parsed
        }
        Some(other) => {
            warn(&format!(
                "fullscreenExitOutput must be a string (got {}); using {}",
                json_kind(other),
                DEFAULT_FULLSCREEN_EXIT_OUTPUT.as_str()
            ));
            DEFAULT_FULLSCREEN_EXIT_OUTPUT
        }
    }
}

fn read_bool(merged: &Map<String, Value>, key: &str, default: bool) -> bool {
    match merged.get(key) {
        None => default,
        Some(Value::Bool(value)) => *value,
        Some(other) => {
            warn(&format!(
                "{key} must be a boolean (got {}); using {default}",
                json_kind(other)
            ));
            default
        }
    }
}

/// Load the provider-request retry budget from the default locations under
/// the current working directory.
pub fn load_provider_retry_policy_default() -> ProviderRetryPolicy {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_provider_retry_policy(&ConfigSources::discover(&cwd))
}

/// Load the provider-request retry budget from `sources`, project over user.
///
/// Mirrors upstream `SettingsManager.getProviderRetrySettings()`
/// (`core/settings-manager.ts:949`): only the `retry.provider` object reaches
/// the provider request layer. The agent-level keys (`retry.enabled`,
/// `retry.maxRetries`, `retry.baseDelayMs`, `retry.maxAgentDelayMs`) belong to
/// the agent retry loop and are deliberately not read here, so a user's
/// agent-level budget cannot silently start retrying raw HTTP calls.
///
/// Every problem degrades to the default for the affected key and warns on
/// stderr, like the other loaders in this module.
pub fn load_provider_retry_policy(sources: &ConfigSources) -> ProviderRetryPolicy {
    let merged = merged_settings(sources);
    let provider = merged
        .get("retry")
        .and_then(Value::as_object)
        .and_then(|retry| retry.get("provider"))
        .and_then(Value::as_object);

    let max_retries = match provider.and_then(|provider| provider.get("maxRetries")) {
        None => DEFAULT_PROVIDER_MAX_RETRIES,
        Some(value) => match value.as_u64().and_then(|raw| u32::try_from(raw).ok()) {
            Some(raw) => raw,
            None => {
                warn(&format!(
                    "retry.provider.maxRetries must be a non-negative integer (got {value}); \
                     provider retrying stays off"
                ));
                DEFAULT_PROVIDER_MAX_RETRIES
            }
        },
    };

    let max_retry_delay_ms = match provider.and_then(|provider| provider.get("maxRetryDelayMs")) {
        None => DEFAULT_PROVIDER_MAX_RETRY_DELAY_MS,
        Some(value) => match value.as_u64() {
            Some(raw) => raw,
            None => {
                warn(&format!(
                    "retry.provider.maxRetryDelayMs must be a non-negative integer (got {value}); \
                     using {DEFAULT_PROVIDER_MAX_RETRY_DELAY_MS}"
                ));
                DEFAULT_PROVIDER_MAX_RETRY_DELAY_MS
            }
        },
    };

    ProviderRetryPolicy::with_max_retry_delay_ms(max_retries, max_retry_delay_ms)
}

/// Load the agent-level retry policy from the default locations under the
/// current working directory.
/// Load the `steeringMode` / `followUpMode` pair from the default locations
/// under the current working directory.
pub fn load_queue_modes_default() -> (QueueMode, QueueMode) {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_queue_modes(&ConfigSources::discover(&cwd))
}

/// Load the two queue modes from `sources`, project over user.
///
/// Upstream `SettingsManager.getSteeringMode()` / `getFollowUpMode()`
/// (`core/settings-manager.ts:756-775`) read the two top-level keys as
/// strings and fall back to `one-at-a-time` for anything missing. An
/// unparsable value takes the same fallback rather than failing the
/// session, like every other slice in this loader.
pub fn load_queue_modes(sources: &ConfigSources) -> (QueueMode, QueueMode) {
    let merged = merged_settings(sources);
    // Not `unwrap_or_default()`: the type's own default is `All` (the
    // in-process `Agent::queue` wants that), while upstream's default for
    // these two settings is `one-at-a-time`.
    let read = |key: &str| {
        merged
            .get(key)
            .and_then(Value::as_str)
            .and_then(QueueMode::parse)
            .unwrap_or(QueueMode::OneAtATime)
    };
    (read("steeringMode"), read("followUpMode"))
}

/// Load the agent-level retry policy from the default locations under the
/// current working directory.
pub fn load_agent_retry_policy_default() -> AgentRetryPolicy {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    load_agent_retry_policy(&ConfigSources::discover(&cwd))
}

/// Load the agent-level retry policy from `sources`, project over user.
///
/// Mirrors upstream `SettingsManager.getRetrySettings()`
/// (`core/settings-manager.ts:915-932`): `retry.enabled`,
/// `retry.maxRetries`, `retry.baseDelayMs` and `retry.maxAgentDelayMs`, with
/// `enabled` defaulting to `true`. The nested `retry.provider` object belongs
/// to the provider request layer and is read by
/// [`load_provider_retry_policy`] instead — the two budgets are independent,
/// exactly like upstream.
///
/// Every problem degrades to the default for the affected key and warns on
/// stderr, like the other loaders in this module.
pub fn load_agent_retry_policy(sources: &ConfigSources) -> AgentRetryPolicy {
    let defaults = AgentRetryPolicy::default();
    let merged = merged_settings(sources);
    let retry = merged.get("retry").and_then(Value::as_object);

    AgentRetryPolicy {
        enabled: read_agent_retry_bool(retry, "enabled", defaults.enabled),
        max_retries: read_agent_retry_u32(retry, "maxRetries", defaults.max_retries),
        base_delay_ms: read_agent_retry_u64(retry, "baseDelayMs", defaults.base_delay_ms),
        // Absent means "no explicit cap": the retry loop applies
        // `DEFAULT_MAX_AGENT_RETRY_DELAY_MS` itself, like upstream's
        // `policy.maxAgentDelayMs ?? DEFAULT_MAX_AGENT_RETRY_DELAY_MS`.
        max_agent_delay_ms: retry
            .and_then(|retry| retry.get("maxAgentDelayMs"))
            .map(|value| match value.as_u64() {
                Some(raw) => raw,
                None => {
                    warn(&format!(
                        "retry.maxAgentDelayMs must be a non-negative integer (got {value}); \
                         using {DEFAULT_MAX_AGENT_RETRY_DELAY_MS}"
                    ));
                    DEFAULT_MAX_AGENT_RETRY_DELAY_MS
                }
            }),
    }
}

/// Read the `retry.enabled` toggle, warning on a malformed value.
fn read_agent_retry_bool(retry: Option<&Map<String, Value>>, key: &str, default: bool) -> bool {
    match retry.and_then(|retry| retry.get(key)) {
        None => default,
        Some(Value::Bool(value)) => *value,
        Some(other) => {
            warn(&format!(
                "retry.{key} must be a boolean (got {}); using {default}",
                json_kind(other)
            ));
            default
        }
    }
}

/// Read one non-negative integer `retry.*` key, warning on a malformed value.
fn read_agent_retry_u64(retry: Option<&Map<String, Value>>, key: &str, default: u64) -> u64 {
    match retry.and_then(|retry| retry.get(key)) {
        None => default,
        Some(value) => match value.as_u64() {
            Some(raw) => raw,
            None => {
                warn(&format!(
                    "retry.{key} must be a non-negative integer (got {value}); using {default}"
                ));
                default
            }
        },
    }
}

/// Read the `retry.maxRetries` attempt budget. Anything above `u32::MAX` is
/// malformed, so the default applies instead of a wrapped count.
fn read_agent_retry_u32(retry: Option<&Map<String, Value>>, key: &str, default: u32) -> u32 {
    let raw = read_agent_retry_u64(retry, key, u64::from(default));
    match u32::try_from(raw) {
        Ok(raw) => raw,
        Err(_) => {
            warn(&format!(
                "retry.{key} must be a non-negative integer (got {raw}); using {default}"
            ));
            default
        }
    }
}

/// Persist one setting into the **user** settings file, creating it when
/// needed, and return the path that was written.
///
/// `key` is a dotted path — `"theme"`, `"fullscreenCopyOnSelect"`,
/// `"compaction.enabled"` — matching the nesting upstream's setters use
/// (`core/settings-manager.ts:790,849,1284`).
///
/// Every other key in the file is preserved verbatim, including comments-free
/// JSON the loader does not understand, so a `/settings` change never drops
/// configuration owned by a newer pi version. The write is atomic: the new
/// document is written to a sibling temporary file and renamed over the
/// target, so an interrupted write cannot truncate the user's settings.
///
/// # Errors
///
/// Fails without touching the file when no user path is known (no `$HOME`),
/// when the existing file cannot be parsed as a JSON object, or when an
/// intermediate segment of `key` is not an object.
pub fn save_user_setting(
    sources: &ConfigSources,
    key: &str,
    value: Value,
) -> anyhow::Result<PathBuf> {
    use anyhow::bail;

    let Some(path) = sources.user.clone() else {
        bail!("no user settings path is known (set $HOME, or $PI_CODING_AGENT_DIR)");
    };
    set_setting_in_file(&path, key, value)?;
    Ok(path)
}

/// Persist one setting into the **project** settings file
/// (`<cwd>/.pi/settings.json`), the counterpart of upstream's
/// `setProject*` setters.
///
/// # Errors
///
/// Refuses when `sources` has no project file — which is what
/// [`ConfigSources::discover`] produces for an untrusted project (upstream
/// `assertProjectTrustedForWrite`) — and refuses global-only keys, which a
/// project file must never carry. Otherwise fails like
/// [`save_user_setting`].
pub fn save_project_setting(
    sources: &ConfigSources,
    key: &str,
    value: Value,
) -> anyhow::Result<PathBuf> {
    use anyhow::bail;

    let Some(path) = sources.project.clone() else {
        bail!("Project is not trusted; refusing to write project settings");
    };
    let top = key.split('.').next().unwrap_or(key);
    if crate::settings::GLOBAL_ONLY_KEYS.contains(&top) {
        bail!("{top} is a global-only setting; refusing to write it to the project settings");
    }
    set_setting_in_file(&path, key, value)?;
    Ok(path)
}

/// Locked read-modify-write of one dotted key in `path`.
fn set_setting_in_file(path: &Path, key: &str, value: Value) -> anyhow::Result<()> {
    crate::settings::with_settings_lock(path, || {
        let mut root = read_object_for_write(path)?.unwrap_or_default();
        set_path(&mut root, key, value)?;
        write_settings_atomically(path, root)
    })
}

/// Serialize `root` and replace `path` atomically (temp sibling + rename).
fn write_settings_atomically(path: &Path, root: Map<String, Value>) -> anyhow::Result<()> {
    use anyhow::Context;

    let mut text =
        serde_json::to_string_pretty(&Value::Object(root)).context("serialize settings.json")?;
    // Two-space indent plus a trailing newline, the shape every other JSON
    // file this crate writes uses (`trust.rs:331`). Upstream's
    // `JSON.stringify(..., null, 2)` omits the newline.
    text.push('\n');

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let temp = temp_sibling(path);
    std::fs::write(&temp, text).with_context(|| format!("write {}", temp.display()))?;
    std::fs::rename(&temp, path)
        .with_context(|| format!("rename {} → {}", temp.display(), path.display()))?;
    Ok(())
}

/// Remove a dotted-path key from the **user** settings file, preserving every
/// other key. Returns the path that was written (or the path that would have
/// been written when the file does not exist yet — nothing is created, since
/// a removal from a missing file is already the desired state).
///
/// Used by the setters whose upstream counterpart writes `undefined`
/// (`setEnabledModels(undefined)`), which `JSON.stringify` drops from the
/// document; a `null` value would not mean the same thing to readers.
pub fn remove_user_setting(sources: &ConfigSources, key: &str) -> anyhow::Result<PathBuf> {
    use anyhow::bail;

    let Some(path) = sources.user.clone() else {
        bail!("no user settings path is known (set $HOME, or $PI_CODING_AGENT_DIR)");
    };
    if !path.exists() {
        return Ok(path);
    }
    crate::settings::with_settings_lock(&path, || {
        let Some(mut root) = read_object_for_write(&path)? else {
            return Ok(());
        };
        remove_path(&mut root, key)?;
        write_settings_atomically(&path, root)
    })?;
    Ok(path)
}

/// Delete the leaf `key` from `root`, walking the same dotted path
/// [`set_path`] writes.
///
/// A missing intermediate object (or a non-object one) is left alone: there
/// is nothing to remove, and the caller asked for the key to be absent.
fn remove_path(root: &mut Map<String, Value>, key: &str) -> anyhow::Result<()> {
    use anyhow::bail;

    let segments: Vec<&str> = key.split('.').collect();
    if segments.iter().any(|segment| segment.is_empty()) {
        bail!("invalid settings key {key:?}");
    }
    let mut cursor = root;
    for segment in &segments[..segments.len() - 1] {
        match cursor.get_mut(*segment) {
            Some(Value::Object(map)) => cursor = map,
            _ => return Ok(()),
        }
    }
    cursor.remove(segments[segments.len() - 1]);
    Ok(())
}

/// Read a settings file for a write: `None` when it does not exist.
///
/// Unlike [`read_object`], a file that exists but does not hold a JSON
/// object is an error — the writer must never replace data it cannot
/// understand.
fn read_object_for_write(path: &Path) -> anyhow::Result<Option<Map<String, Value>>> {
    use anyhow::{bail, Context};

    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
    };
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    match serde_json::from_str::<Value>(raw) {
        // Upstream `persistScopedSettings` migrates the file it rewrites, so
        // a write also retires the legacy keys.
        Ok(Value::Object(mut map)) => {
            crate::settings::migrate_settings(&mut map);
            Ok(Some(map))
        }
        Ok(other) => bail!(
            "{}: expected a JSON object, got {} — refusing to overwrite it",
            path.display(),
            json_kind(&other)
        ),
        Err(err) => bail!(
            "{}: invalid JSON ({err}) — refusing to overwrite it",
            path.display()
        ),
    }
}

/// Set a dotted `key` in `root`, creating intermediate objects.
fn set_path(root: &mut Map<String, Value>, key: &str, value: Value) -> anyhow::Result<()> {
    use anyhow::bail;

    let mut segments = key.split('.').peekable();
    let mut cursor = root;
    while let Some(segment) = segments.next() {
        if segment.is_empty() {
            bail!("invalid settings key {key:?}");
        }
        if segments.peek().is_none() {
            cursor.insert(segment.to_string(), value);
            return Ok(());
        }
        let entry = cursor
            .entry(segment.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        cursor = match entry {
            Value::Object(map) => map,
            other => bail!(
                "settings key {key:?}: {segment} is {}, not an object",
                json_kind(other)
            ),
        };
    }
    // `key` was empty, so no segment was consumed.
    bail!("invalid settings key {key:?}")
}

/// Sibling temporary path for `path`, used for the atomic replace.
fn temp_sibling(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| SETTINGS_FILE_NAME.to_string());
    path.with_file_name(format!(".{name}.tmp"))
}

/// Read the two settings files and merge them, project over user.
///
/// Each layer is migrated ([`crate::settings::migrate_settings`]), the merge
/// follows upstream `deepMergeSettings` (including the `defaultTools` rule),
/// and the global-only keys are taken from the user layer alone. A `None`
/// project path — an untrusted project — contributes nothing.
///
/// Missing files are silent; unreadable or malformed files warn and are
/// ignored.
fn merged_settings(sources: &ConfigSources) -> Map<String, Value> {
    let user = sources.user.as_deref().and_then(read_object);
    let project = sources.project.as_deref().and_then(read_object);

    let user = user.unwrap_or_default();
    let Some(project) = project else {
        return user;
    };
    let mut merged = crate::settings::merge_settings(&user, &project);
    for key in crate::settings::GLOBAL_ONLY_KEYS {
        match user.get(key) {
            Some(value) => {
                merged.insert(key.to_string(), value.clone());
            }
            None => {
                merged.remove(key);
            }
        }
    }
    merged
}

/// Load the compaction settings from `sources`, project over user.
///
/// Every problem degrades to the default value for the affected key and
/// emits a warning on stderr; the loader itself never panics on user
/// input.
pub fn load_compaction_settings(sources: &ConfigSources) -> CompactionSettings {
    let merged = merged_settings(sources);

    CompactionSettings {
        enabled: read_auto_compact(&merged),
        reserve_tokens: read_token(&merged, "reserveTokens", DEFAULT_RESERVE_TOKENS),
        keep_recent_tokens: read_token(&merged, "keepRecentTokens", DEFAULT_KEEP_RECENT_TOKENS),
    }
}

/// Read one of the two `compaction` token settings, falling back to
/// `default` when it is missing or malformed.
fn read_token(merged: &Map<String, Value>, key: &str, default: u32) -> u32 {
    let Some(value) = merged
        .get("compaction")
        .and_then(Value::as_object)
        .and_then(|c| c.get(key))
    else {
        return default;
    };
    match value.as_u64().and_then(|raw| u32::try_from(raw).ok()) {
        Some(raw) => raw,
        None => {
            warn(&format!(
                "compaction.{key} must be a non-negative integer (got {value}); using {default}"
            ));
            default
        }
    }
}

/// The auto-compaction toggle. Upstream spells it `compaction.enabled`;
/// the Stage 27 task also accepts a top-level `autoCompact` boolean.
fn read_auto_compact(merged: &Map<String, Value>) -> bool {
    if let Some(value) = merged
        .get("compaction")
        .and_then(Value::as_object)
        .and_then(|c| c.get("enabled"))
    {
        return match value.as_bool() {
            Some(enabled) => enabled,
            None => {
                warn(&format!(
                    "compaction.enabled must be a boolean (got {value}); using {DEFAULT_AUTO_COMPACT}"
                ));
                DEFAULT_AUTO_COMPACT
            }
        };
    }
    match merged.get("autoCompact") {
        None => DEFAULT_AUTO_COMPACT,
        Some(value) => match value.as_bool() {
            Some(enabled) => enabled,
            None => {
                warn(&format!(
                    "autoCompact must be a boolean (got {value}); using {DEFAULT_AUTO_COMPACT}"
                ));
                DEFAULT_AUTO_COMPACT
            }
        },
    }
}

/// Read and parse one settings file.
///
/// Missing files are silent (the default locations routinely do not
/// exist); unreadable or malformed files warn and are ignored.
fn read_object(path: &Path) -> Option<Map<String, Value>> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            warn(&format!("cannot read {}: {err}", path.display()));
            return None;
        }
    };
    // Editors on Windows routinely leave a BOM behind.
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(mut map)) => {
            crate::settings::migrate_settings(&mut map);
            Some(map)
        }
        Ok(other) => {
            warn(&format!(
                "{}: expected a JSON object, got {}",
                path.display(),
                json_kind(&other)
            ));
            None
        }
        Err(err) => {
            warn(&format!("{}: invalid JSON ({err})", path.display()));
            None
        }
    }
}

/// Human-readable JSON type for warning messages.
fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// Report a settings problem.
///
/// A `/settings` write reloads settings with the TUI up, so this can fire
/// while a frame is on screen: stderr there is the frame writer's tty,
/// and a line written to it interleaves with the frame flush (see
/// `crate::tui_log_sink`). `note!` is stderr when nobody is drawing and a
/// queued line the render loop puts in the transcript when someone is.
fn warn(message: &str) {
    pi_tui::note!("pi: settings: {message}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_extensions::policy_rollout::RolloutStage as RolloutStageAlias;

    fn write(dir: &Path, name: &str, contents: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, contents).expect("write settings");
        path
    }

    fn settings(user: Option<&Path>, project: Option<&Path>) -> CompactionSettings {
        load_compaction_settings(&ConfigSources {
            user: user.map(Path::to_path_buf),
            project: project.map(Path::to_path_buf),
        })
    }

    fn retry_policy(user: Option<&Path>, project: Option<&Path>) -> ProviderRetryPolicy {
        load_provider_retry_policy(&ConfigSources {
            user: user.map(Path::to_path_buf),
            project: project.map(Path::to_path_buf),
        })
    }

    /// Load the agent-level retry policy for a test's user / project pair.
    fn agent_retry_policy(user: Option<&Path>, project: Option<&Path>) -> AgentRetryPolicy {
        load_agent_retry_policy(&ConfigSources {
            user: user.map(Path::to_path_buf),
            project: project.map(Path::to_path_buf),
        })
    }

    fn rollout_stage(user: Option<&Path>, project: Option<&Path>) -> RolloutStageAlias {
        load_extension_policy_rollout(&ConfigSources {
            user: user.map(Path::to_path_buf),
            project: project.map(Path::to_path_buf),
        })
    }

    /// The stage has to be movable, and it has to be reachable at all:
    /// a knob no settings file can set is the same defect class as a
    /// module nothing calls, one layer up.
    #[test]
    fn the_policy_rollout_stage_is_settable_and_defaults_to_measuring() {
        use pi_extensions::policy_rollout::RolloutStage;

        let dir = tempfile::tempdir().expect("tempdir");
        // Absent: measure, refuse nothing. A workspace that never opted
        // in must not start out stricter than one that did.
        assert_eq!(rollout_stage(None, None), RolloutStage::ReportOnly);
        let bare = write(dir.path(), "bare.json", r#"{"defaultModel":"faux"}"#);
        assert_eq!(rollout_stage(Some(&bare), None), RolloutStage::ReportOnly);

        let project = write(
            dir.path(),
            "project.json",
            r#"{"extensions":{"policyRollout":"enforce"}}"#,
        );
        assert_eq!(rollout_stage(None, Some(&project)), RolloutStage::Enforce);
        let baseline = write(
            dir.path(),
            "baseline.json",
            r#"{"extensions":{"policyRollout":"baseline"}}"#,
        );
        assert_eq!(rollout_stage(None, Some(&baseline)), RolloutStage::Baseline);
    }

    /// A typo must not be the thing that tightens enforcement.
    #[test]
    fn an_unrecognised_rollout_stage_falls_back_to_measuring() {
        use pi_extensions::policy_rollout::RolloutStage;

        let dir = tempfile::tempdir().expect("tempdir");
        for body in [
            r#"{"extensions":{"policyRollout":"strict"}}"#,
            r#"{"extensions":{"policyRollout":true}}"#,
            r#"{"extensions":{"policyRollout":null}}"#,
        ] {
            let path = write(dir.path(), "settings.json", body);
            assert_eq!(
                rollout_stage(None, Some(&path)),
                RolloutStage::ReportOnly,
                "{body} tightened enforcement"
            );
        }
    }

    /// A relative baseline path resolves against the file that named
    /// it, not the process cwd — pi is routinely started from a
    /// subdirectory, and a baseline that silently resolved elsewhere
    /// would enforce a different extension set than the operator read.
    #[test]
    fn a_relative_baseline_path_resolves_against_the_project_settings() {
        use pi_extensions::policy_snapshot::Capability;

        let dir = tempfile::tempdir().expect("tempdir");
        let pi_dir = dir.path().join(".pi");
        std::fs::create_dir_all(&pi_dir).expect("mkdir .pi");
        std::fs::write(
            pi_dir.join("baseline.json"),
            r#"{"probe_ext":["fs.write"]}"#,
        )
        .expect("write baseline");
        let settings = write(
            &pi_dir,
            "settings.json",
            r#"{"extensions":{"capabilityBaseline":"baseline.json"}}"#,
        );

        let baseline = load_extension_capability_baseline(&ConfigSources {
            user: None,
            project: Some(settings),
        });
        let granted = baseline.grants("probe_ext").expect("probe_ext row");
        assert!(granted.contains(&Capability::FsWrite), "{granted:?}");

        // Started from a different cwd, the same file resolves the same.
        let elsewhere = load_extension_capability_baseline(&ConfigSources {
            user: None,
            project: Some(dir.path().join("sub/deep/settings.json")),
        });
        assert!(
            elsewhere.is_empty(),
            "a missing settings file produced a baseline"
        );
    }

    /// An unreadable baseline resolves to *no* baseline, which under
    /// `enforce` refuses nothing. A path typo must not take every
    /// extension in the workspace offline.
    #[test]
    fn a_missing_or_malformed_baseline_degrades_to_no_baseline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = write(
            dir.path(),
            "missing.json",
            r#"{"extensions":{"capabilityBaseline":"nope.json"}}"#,
        );
        assert!(load_extension_capability_baseline(&ConfigSources {
            user: None,
            project: Some(missing),
        })
        .is_empty());

        std::fs::write(dir.path().join("bad.json"), r#"{"ext":["teleport"]}"#).expect("write");
        let malformed = write(
            dir.path(),
            "malformed.json",
            r#"{"extensions":{"capabilityBaseline":"bad.json"}}"#,
        );
        assert!(load_extension_capability_baseline(&ConfigSources {
            user: None,
            project: Some(malformed),
        })
        .is_empty());
    }

    #[test]
    fn missing_files_yield_defaults() {
        assert_eq!(settings(None, None), DEFAULT_COMPACTION_SETTINGS);
    }

    #[test]
    fn project_overrides_user_key_by_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "user.json",
            r#"{"compaction":{"reserveTokens": 4096, "keepRecentTokens": 1234}}"#,
        );
        let project = write(
            dir.path(),
            "project.json",
            r#"{"compaction":{"reserveTokens": 2048}}"#,
        );
        let resolved = settings(Some(&user), Some(&project));
        // Project wins for reserveTokens; the untouched key falls through.
        assert_eq!(
            resolved,
            CompactionSettings {
                enabled: true,
                reserve_tokens: 2048,
                keep_recent_tokens: 1234,
            }
        );
    }

    #[test]
    fn missing_compaction_object_keeps_other_keys_at_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(dir.path(), "user.json", r#"{"defaultModel":"faux"}"#);
        assert_eq!(settings(Some(&user), None), DEFAULT_COMPACTION_SETTINGS);
    }

    #[test]
    fn malformed_json_degrades_to_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(dir.path(), "user.json", "{ not json");
        let project = write(dir.path(), "project.json", "42");
        assert_eq!(
            settings(Some(&user), Some(&project)),
            DEFAULT_COMPACTION_SETTINGS
        );
    }

    #[test]
    fn malformed_values_fall_back_per_field() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "user.json",
            r#"{"compaction":{"reserveTokens": -5, "keepRecentTokens": "lots"}}"#,
        );
        let resolved = settings(Some(&user), None);
        assert_eq!(resolved.reserve_tokens, DEFAULT_RESERVE_TOKENS);
        assert_eq!(resolved.keep_recent_tokens, DEFAULT_KEEP_RECENT_TOKENS);
        assert!(resolved.enabled);
    }

    #[test]
    fn zero_is_a_valid_token_setting() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "user.json",
            r#"{"compaction":{"reserveTokens": 0, "keepRecentTokens": 0}}"#,
        );
        let resolved = settings(Some(&user), None);
        assert_eq!(resolved.reserve_tokens, 0);
        assert_eq!(resolved.keep_recent_tokens, 0);
    }

    #[test]
    fn compaction_enabled_and_auto_compact_control_the_toggle() {
        let dir = tempfile::tempdir().expect("tempdir");

        let disabled = write(dir.path(), "a.json", r#"{"compaction":{"enabled":false}}"#);
        assert!(!settings(Some(&disabled), None).enabled);

        let alias = write(dir.path(), "b.json", r#"{"autoCompact":false}"#);
        assert!(!settings(Some(&alias), None).enabled);

        // The upstream spelling wins when both are present.
        let both = write(
            dir.path(),
            "c.json",
            r#"{"autoCompact":false,"compaction":{"enabled":true}}"#,
        );
        assert!(settings(Some(&both), None).enabled);

        let bad = write(dir.path(), "d.json", r#"{"autoCompact":"no"}"#);
        assert!(settings(Some(&bad), None).enabled);
    }

    #[test]
    fn project_toggle_overrides_user_toggle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "user.json",
            r#"{"compaction":{"enabled":false}}"#,
        );
        let project = write(
            dir.path(),
            "project.json",
            r#"{"compaction":{"enabled":true}}"#,
        );
        assert!(settings(Some(&user), Some(&project)).enabled);
    }

    #[test]
    fn discover_points_at_agent_and_project_files() {
        let sources = ConfigSources::discover(Path::new("/work"));
        assert_eq!(
            sources.project,
            Some(PathBuf::from("/work/.pi/settings.json"))
        );
        if let Some(user) = sources.user {
            assert!(user.ends_with(".pi/agent/settings.json"), "{user:?}");
        }
    }

    #[test]
    fn ui_settings_default_to_no_theme_and_copy_on_select() {
        assert_eq!(
            load_ui_settings(&ConfigSources::default()),
            UiSettings::default()
        );
        assert!(load_ui_settings(&ConfigSources::default()).fullscreen_copy_on_select);
    }

    #[test]
    fn ui_settings_read_both_keys_project_over_user() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "user.json",
            r#"{"theme":"light","fullscreenCopyOnSelect":false}"#,
        );
        let project = write(dir.path(), "project.json", r#"{"theme":"dark"}"#);

        let settings = load_ui_settings(&ConfigSources {
            user: Some(user.clone()),
            project: Some(project),
        });
        assert_eq!(settings.theme.as_deref(), Some("dark"));
        assert!(
            !settings.fullscreen_copy_on_select,
            "the user value survives"
        );

        let user_only = load_ui_settings(&ConfigSources {
            user: Some(user),
            project: None,
        });
        assert_eq!(user_only.theme.as_deref(), Some("light"));
    }

    #[test]
    fn ui_settings_fall_back_per_field_on_malformed_values() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "user.json",
            r#"{"theme":42,"fullscreenCopyOnSelect":"yes"}"#,
        );
        let settings = load_ui_settings(&ConfigSources {
            user: Some(user),
            project: None,
        });
        assert_eq!(settings, UiSettings::default());
    }

    #[test]
    fn ui_settings_read_the_thinking_and_dropdown_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "user.json",
            r#"{"hideThinkingBlock":true,"autocompleteMaxVisible":10}"#,
        );
        let settings = load_ui_settings(&ConfigSources {
            user: Some(user),
            project: None,
        });
        assert!(settings.hide_thinking_block);
        assert_eq!(settings.autocomplete_max_visible, 10);
        assert!(!settings.quiet_startup, "unset keys keep their default");
    }

    #[test]
    fn ui_settings_read_quiet_startup() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(dir.path(), "user.json", r#"{"quietStartup":true}"#);
        let settings = load_ui_settings(&ConfigSources {
            user: Some(user),
            project: None,
        });
        assert!(settings.quiet_startup);
    }

    #[test]
    fn fullscreen_exit_output_round_trips_through_its_settings_spelling() {
        assert_eq!(
            FullscreenExitOutput::parse("resume-hint"),
            FullscreenExitOutput::ResumeHint
        );
        assert_eq!(
            FullscreenExitOutput::parse("transcript"),
            FullscreenExitOutput::Transcript
        );
        // Upstream's getter is `=== "resume-hint" ? … : "transcript"`, so any
        // other literal is the default rather than an error.
        assert_eq!(
            FullscreenExitOutput::parse("elsewhere"),
            FullscreenExitOutput::Transcript
        );
        assert_eq!(FullscreenExitOutput::ResumeHint.as_str(), "resume-hint");
        assert_eq!(FullscreenExitOutput::Transcript.as_str(), "transcript");
        assert_eq!(
            DEFAULT_FULLSCREEN_EXIT_OUTPUT,
            FullscreenExitOutput::Transcript
        );
    }

    #[test]
    fn ui_settings_read_fullscreen_exit_output() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "user.json",
            r#"{"fullscreenExitOutput":"resume-hint"}"#,
        );
        let settings = load_ui_settings(&ConfigSources {
            user: Some(user),
            project: None,
        });
        assert_eq!(
            settings.fullscreen_exit_output,
            FullscreenExitOutput::ResumeHint
        );
    }

    #[test]
    fn ui_settings_keep_the_default_exit_output_for_unusable_values() {
        let dir = tempfile::tempdir().expect("tempdir");
        for value in [r#""weird""#, "42", "null"] {
            let user = write(
                dir.path(),
                "user.json",
                &format!(r#"{{"fullscreenExitOutput":{value}}}"#),
            );
            let settings = load_ui_settings(&ConfigSources {
                user: Some(user),
                project: None,
            });
            assert_eq!(
                settings.fullscreen_exit_output, DEFAULT_FULLSCREEN_EXIT_OUTPUT,
                "{value} must not select a mode the driver cannot honour"
            );
        }
    }

    #[test]
    fn ui_settings_keep_the_stored_dropdown_height_raw() {
        // Upstream's getter does not clamp (`core/settings-manager.ts:1383`);
        // the 3..=20 clamp lives in the editor's setter. The loader must
        // therefore hand out what is on disk so `/settings` can report the
        // clamped, *effective* value rather than the stored one.
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(dir.path(), "user.json", r#"{"autocompleteMaxVisible":100}"#);
        let settings = load_ui_settings(&ConfigSources {
            user: Some(user),
            project: None,
        });
        assert_eq!(settings.autocomplete_max_visible, 100);
    }

    #[test]
    fn ui_settings_fall_back_on_malformed_thinking_and_dropdown_values() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "user.json",
            r#"{"hideThinkingBlock":"yes","autocompleteMaxVisible":"ten","quietStartup":1}"#,
        );
        let settings = load_ui_settings(&ConfigSources {
            user: Some(user),
            project: None,
        });
        assert_eq!(settings, UiSettings::default());
        assert!(!settings.hide_thinking_block);
        assert_eq!(settings.autocomplete_max_visible, 5);
        assert!(!settings.quiet_startup);
    }

    #[test]
    fn ui_settings_reject_a_negative_dropdown_height() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(dir.path(), "user.json", r#"{"autocompleteMaxVisible":-3}"#);
        let settings = load_ui_settings(&ConfigSources {
            user: Some(user),
            project: None,
        });
        assert_eq!(settings.autocomplete_max_visible, 5);
    }

    #[test]
    fn the_project_file_wins_for_the_new_keys_too() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "user.json",
            r#"{"hideThinkingBlock":false,"quietStartup":false}"#,
        );
        let project = write(
            dir.path(),
            "project.json",
            r#"{"hideThinkingBlock":true,"quietStartup":true}"#,
        );
        let settings = load_ui_settings(&ConfigSources {
            user: Some(user),
            project: Some(project),
        });
        assert!(settings.hide_thinking_block);
        assert!(settings.quiet_startup);
    }

    #[test]
    fn agent_retry_defaults_match_upstream_settings() {
        let policy = agent_retry_policy(None, None);
        assert_eq!(
            policy,
            AgentRetryPolicy::default(),
            "missing files leave the agent retry loop at upstream's defaults"
        );
        assert!(policy.enabled, "`retry.enabled ?? true`");
        assert_eq!(policy.max_retries, 3);
        assert_eq!(policy.base_delay_ms, 2_000);
        assert_eq!(
            policy.max_agent_delay_ms, None,
            "an absent cap is resolved by the retry loop, not the loader"
        );
    }

    #[test]
    fn agent_retry_slice_is_read_project_over_user() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "user.json",
            r#"{"retry":{"maxRetries":5,"baseDelayMs":500,"maxAgentDelayMs":1000}}"#,
        );
        let project = write(dir.path(), "project.json", r#"{"retry":{"maxRetries":1}}"#);

        let resolved = agent_retry_policy(Some(&user), Some(&project));
        assert_eq!(resolved.max_retries, 1, "project wins for maxRetries");
        assert_eq!(
            resolved.base_delay_ms, 500,
            "the untouched user key falls through"
        );
        assert_eq!(resolved.max_agent_delay_ms, Some(1_000));
        assert!(resolved.enabled);
    }

    #[test]
    fn agent_retry_can_be_disabled() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(dir.path(), "user.json", r#"{"retry":{"enabled":false}}"#);
        let resolved = agent_retry_policy(Some(&user), None);
        assert!(!resolved.enabled);
        // The other keys keep their upstream defaults.
        assert_eq!(resolved.max_retries, 3);
        assert_eq!(resolved.base_delay_ms, 2_000);
    }

    #[test]
    fn malformed_agent_retry_values_fall_back_per_field() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "user.json",
            r#"{"retry":{"enabled":"yes","maxRetries":-1,"baseDelayMs":"soon","maxAgentDelayMs":true}}"#,
        );
        let resolved = agent_retry_policy(Some(&user), None);
        // Every malformed key falls back to its default; a bad explicit cap
        // keeps the effective 60 s cap instead of reporting "unset".
        assert_eq!(
            resolved,
            AgentRetryPolicy {
                max_agent_delay_ms: Some(DEFAULT_MAX_AGENT_RETRY_DELAY_MS),
                ..AgentRetryPolicy::default()
            }
        );

        // A zero cap is valid and disables the backoff (upstream).
        let zeroed = write(
            dir.path(),
            "zeroed.json",
            r#"{"retry":{"baseDelayMs":0,"maxAgentDelayMs":0}}"#,
        );
        let resolved = agent_retry_policy(Some(&zeroed), None);
        assert_eq!(resolved.base_delay_ms, 0);
        assert_eq!(resolved.max_agent_delay_ms, Some(0));
    }

    #[test]
    fn provider_retry_keys_do_not_change_the_agent_budget() {
        // The inverse of `agent_level_retry_keys_do_not_turn_on_provider_retrying`:
        // `retry.provider` is the provider request layer's object, so the
        // agent-level loop keeps its defaults.
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "user.json",
            r#"{"retry":{"provider":{"maxRetries":9,"maxRetryDelayMs":1}}}"#,
        );
        assert_eq!(
            agent_retry_policy(Some(&user), None),
            AgentRetryPolicy::default()
        );
    }

    #[test]
    fn provider_retry_defaults_to_no_retries_with_a_sixty_second_cap() {
        assert_eq!(
            retry_policy(None, None),
            ProviderRetryPolicy::default(),
            "missing files leave provider retrying off, like upstream"
        );
        assert!(!retry_policy(None, None).is_enabled());
        assert_eq!(
            retry_policy(None, None).max_retry_delay_ms,
            DEFAULT_PROVIDER_MAX_RETRY_DELAY_MS
        );
    }

    #[test]
    fn provider_retry_slice_is_read_project_over_user() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "user.json",
            r#"{"retry":{"provider":{"maxRetries":2,"maxRetryDelayMs":1000}}}"#,
        );
        let project = write(
            dir.path(),
            "project.json",
            r#"{"retry":{"provider":{"maxRetries":5}}}"#,
        );

        let resolved = retry_policy(Some(&user), Some(&project));
        assert_eq!(resolved.max_retries, 5, "project wins for maxRetries");
        assert_eq!(
            resolved.max_retry_delay_ms, 1_000,
            "the untouched user key falls through"
        );
        assert!(resolved.is_enabled());

        let user_only = retry_policy(Some(&user), None);
        assert_eq!(user_only.max_retries, 2);
    }

    #[test]
    fn agent_level_retry_keys_do_not_turn_on_provider_retrying() {
        // `retry.maxRetries` is the agent-level budget; the provider layer
        // reads `retry.provider.maxRetries` and nothing else.
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "user.json",
            r#"{"retry":{"enabled":true,"maxRetries":3,"baseDelayMs":2000}}"#,
        );
        assert!(!retry_policy(Some(&user), None).is_enabled());
    }

    #[test]
    fn malformed_provider_retry_values_fall_back_per_field() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "user.json",
            r#"{"retry":{"provider":{"maxRetries":-1,"maxRetryDelayMs":"soon"}}}"#,
        );
        let resolved = retry_policy(Some(&user), None);
        assert_eq!(resolved.max_retries, DEFAULT_PROVIDER_MAX_RETRIES);
        assert_eq!(
            resolved.max_retry_delay_ms,
            DEFAULT_PROVIDER_MAX_RETRY_DELAY_MS
        );

        // A zero cap is valid and means "no limit" (upstream).
        let uncapped = write(
            dir.path(),
            "uncapped.json",
            r#"{"retry":{"provider":{"maxRetries":1,"maxRetryDelayMs":0}}}"#,
        );
        let resolved = retry_policy(Some(&uncapped), None);
        assert_eq!(resolved.max_retries, 1);
        assert_eq!(resolved.max_retry_delay_ms, 0);
    }

    #[test]
    fn enabled_models_round_trips_through_the_user_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = dir.path().join(SETTINGS_FILE_NAME);
        let sources = ConfigSources {
            user: Some(user.clone()),
            project: None,
        };
        assert_eq!(load_enabled_models(&sources), None, "absent key = no scope");

        let patterns = vec![
            "anthropic/claude-sonnet-4".to_string(),
            "openai/gpt-5".to_string(),
        ];
        save_enabled_models(&sources, Some(&patterns)).expect("save");
        assert_eq!(load_enabled_models(&sources), Some(patterns.clone()));
        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&user).expect("read")).expect("json");
        assert_eq!(parsed["enabledModels"], serde_json::json!(patterns));

        // `setEnabledModels(undefined)` removes the key instead of writing
        // `null`, so a reader never has to tell the two apart.
        save_enabled_models(&sources, None).expect("remove");
        assert_eq!(load_enabled_models(&sources), None);
        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&user).expect("read")).expect("json");
        assert!(parsed.get("enabledModels").is_none(), "{parsed}");
    }

    #[test]
    fn save_enabled_models_preserves_other_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            SETTINGS_FILE_NAME,
            r#"{"theme":"light","compaction":{"enabled":false}}"#,
        );
        let sources = ConfigSources {
            user: Some(user.clone()),
            project: None,
        };

        save_enabled_models(&sources, Some(&["faux/faux".to_string()])).expect("save");
        save_enabled_models(&sources, None).expect("remove");

        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&user).expect("read")).expect("json");
        assert_eq!(parsed["theme"], serde_json::json!("light"));
        assert_eq!(parsed["compaction"]["enabled"], serde_json::json!(false));
    }

    #[test]
    fn malformed_enabled_models_degrades_to_no_scope() {
        let dir = tempfile::tempdir().expect("tempdir");
        for (contents, expected) in [
            (r#"{"enabledModels":"faux/faux"}"#, None),
            (r#"{"enabledModels":[]}"#, None),
            (
                r#"{"enabledModels":["faux/faux", 42]}"#,
                Some(vec!["faux/faux".to_string()]),
            ),
        ] {
            let user = write(dir.path(), SETTINGS_FILE_NAME, contents);
            let sources = ConfigSources {
                user: Some(user),
                project: None,
            };
            assert_eq!(load_enabled_models(&sources), expected, "{contents}");
        }
    }

    #[test]
    fn project_enabled_models_do_not_leak_into_the_user_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(dir.path(), "user.json", r#"{"theme":"dark"}"#);
        let project = write(
            dir.path(),
            "project.json",
            r#"{"enabledModels":["faux/from-project"]}"#,
        );
        let sources = ConfigSources {
            user: Some(user.clone()),
            project: Some(project),
        };
        // The merged view sees the project list (project over user)...
        assert_eq!(
            load_enabled_models(&sources),
            Some(vec!["faux/from-project".to_string()])
        );
        // ...but a save only ever rewrites the user file.
        save_enabled_models(&sources, Some(&["faux/user".to_string()])).expect("save");
        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&user).expect("read")).expect("json");
        assert_eq!(parsed["enabledModels"], serde_json::json!(["faux/user"]));
    }

    #[test]
    fn removing_from_a_missing_file_is_not_an_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = dir.path().join(SETTINGS_FILE_NAME);
        let sources = ConfigSources {
            user: Some(user.clone()),
            project: None,
        };
        save_enabled_models(&sources, None).expect("no-op removal");
        assert!(!user.exists(), "a removal must not create the file");
    }

    #[test]
    fn save_user_setting_creates_the_file_and_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = dir.path().join("agent").join(SETTINGS_FILE_NAME);
        let sources = ConfigSources {
            user: Some(user.clone()),
            project: None,
        };

        let written = save_user_setting(
            &sources,
            "theme",
            serde_json::Value::String("light".to_string()),
        )
        .expect("save");
        assert_eq!(written, user);
        let text = std::fs::read_to_string(&user).expect("read back");
        assert_eq!(text, "{\n  \"theme\": \"light\"\n}\n");
        // The temporary sibling is renamed away, never left behind.
        assert!(!user.with_file_name(".settings.json.tmp").exists());
        assert_eq!(
            load_ui_settings(&sources).theme.as_deref(),
            Some("light"),
            "the writer produces a file the loader reads back"
        );
    }

    #[test]
    fn save_user_setting_preserves_unknown_keys_and_nests_dotted_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            SETTINGS_FILE_NAME,
            r#"{"defaultModel":"faux","compaction":{"reserveTokens":4096}}"#,
        );
        let sources = ConfigSources {
            user: Some(user.clone()),
            project: None,
        };

        save_user_setting(
            &sources,
            "compaction.enabled",
            serde_json::Value::Bool(false),
        )
        .expect("save");

        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&user).expect("read")).expect("json");
        // The unknown top-level key is untouched...
        assert_eq!(parsed["defaultModel"], serde_json::json!("faux"));
        // ...and the untouched sibling inside the nested object too.
        assert_eq!(
            parsed["compaction"]["reserveTokens"],
            serde_json::json!(4096)
        );
        assert_eq!(parsed["compaction"]["enabled"], serde_json::json!(false));
        assert!(!load_compaction_settings(&sources).enabled);
    }

    #[test]
    fn save_user_setting_refuses_to_clobber_an_unparsable_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(dir.path(), SETTINGS_FILE_NAME, "{ not json");
        let sources = ConfigSources {
            user: Some(user.clone()),
            project: None,
        };

        let err = save_user_setting(
            &sources,
            "theme",
            serde_json::Value::String("light".to_string()),
        )
        .expect_err("must refuse");
        assert!(err.to_string().contains("invalid JSON"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&user).expect("read"),
            "{ not json",
            "the user's file is byte-for-byte intact"
        );
    }

    #[test]
    fn save_user_setting_rejects_a_scalar_intermediate_segment() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(dir.path(), SETTINGS_FILE_NAME, r#"{"compaction":true}"#);
        let sources = ConfigSources {
            user: Some(user.clone()),
            project: None,
        };

        let err = save_user_setting(
            &sources,
            "compaction.enabled",
            serde_json::Value::Bool(false),
        )
        .expect_err("must refuse");
        assert!(err.to_string().contains("not an object"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&user).expect("read"),
            r#"{"compaction":true}"#
        );
    }

    #[test]
    fn save_user_setting_without_a_path_fails() {
        let sources = ConfigSources {
            user: None,
            project: None,
        };
        assert!(save_user_setting(
            &sources,
            "theme",
            serde_json::Value::String("light".to_string())
        )
        .is_err());
    }

    fn sources_at(user: Option<&Path>) -> ConfigSources {
        ConfigSources {
            user: user.map(Path::to_path_buf),
            project: None,
        }
    }

    #[test]
    fn http_proxy_is_read_from_settings() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "settings.json",
            r#"{"httpProxy":"http://127.0.0.1:4780"}"#,
        );
        assert_eq!(
            load_http_proxy(&sources_at(Some(&user))).as_deref(),
            Some("http://127.0.0.1:4780")
        );
    }

    #[test]
    fn http_proxy_treats_blank_and_non_string_values_as_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let blank = write(dir.path(), "blank.json", r#"{"httpProxy":"   "}"#);
        let numeric = write(dir.path(), "numeric.json", r#"{"httpProxy":8080}"#);
        let missing = write(dir.path(), "missing.json", r#"{}"#);
        assert_eq!(load_http_proxy(&sources_at(Some(&blank))), None);
        assert_eq!(load_http_proxy(&sources_at(Some(&numeric))), None);
        assert_eq!(load_http_proxy(&sources_at(Some(&missing))), None);
    }

    #[test]
    fn a_per_model_thinking_level_wins_over_the_global_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "settings.json",
            r#"{"defaultThinkingLevel":"low","modelThinkingLevels":{"lumos/deepseek-v4.1-flash":"high"}}"#,
        );
        let sources = sources_at(Some(&user));
        assert_eq!(
            thinking_level_for_model_switch(
                &sources,
                "lumos",
                "deepseek-v4.1-flash",
                ThinkingLevel::Medium
            ),
            ThinkingLevel::High
        );
        // A model with no entry of its own still gets the global default,
        // not the level the session happened to be on.
        assert_eq!(
            thinking_level_for_model_switch(
                &sources,
                "minimax-cn",
                "MiniMax-M2.7",
                ThinkingLevel::Medium
            ),
            ThinkingLevel::Low
        );
    }

    #[test]
    fn without_any_setting_the_session_level_carries_over() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(dir.path(), "settings.json", r#"{}"#);
        assert_eq!(
            thinking_level_for_model_switch(
                &sources_at(Some(&user)),
                "lumos",
                "deepseek-v4.1-flash",
                ThinkingLevel::Medium
            ),
            ThinkingLevel::Medium
        );
    }

    #[test]
    fn a_malformed_per_model_entry_is_skipped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let user = write(
            dir.path(),
            "settings.json",
            r#"{"defaultThinkingLevel":"low","modelThinkingLevels":{"lumos/deepseek-v4.1-flash":"bogus"}}"#,
        );
        // The bad entry is ignored, so the global default applies — not the
        // session level, which is what a silent parse failure would leave.
        assert_eq!(
            thinking_level_for_model_switch(
                &sources_at(Some(&user)),
                "lumos",
                "deepseek-v4.1-flash",
                ThinkingLevel::Medium
            ),
            ThinkingLevel::Low
        );
    }
}
