//! Settings layers: load, migrate, merge, typed getters and locked writes.
//!
//! Rust port of the parts of `core/settings-manager.ts` that are not a single
//! key loader in [`crate::config`]:
//!
//! * [`migrate_settings`] — upstream `SettingsManager.migrateSettings`, run on
//!   every layer as it is read (and on the file a writer rewrites), so a
//!   legacy key is understood everywhere without a separate pass.
//! * [`merge_settings`] — upstream `deepMergeSettings`: objects merge key by
//!   key, every other value is replaced, and `defaultTools` follows its own
//!   `+name` / `-name` append rule.
//! * [`SettingsSnapshot`] — upstream `SettingsManager` as a read-only, cached
//!   value: the global layer, the project layer (empty unless the project is
//!   trusted), the merged view, and the problems found while loading. Typed
//!   getters cover the keys that have no dedicated loader in
//!   [`crate::config`] yet.
//! * [`with_settings_lock`] — the write lock. Upstream uses `proper-lockfile`,
//!   whose lock is a sibling `<file>.lock` *directory*; this module takes the
//!   same directory, so a TypeScript `pi` and this binary writing the same
//!   `settings.json` exclude each other.
//!
//! # Trust
//!
//! The project layer is only read when [`ConfigSources::project`] is `Some`,
//! and [`ConfigSources::discover`] only fills it for a trusted project
//! (upstream `loadFromStorage` returns `{}` for an untrusted project). The
//! global-only keys ([`GLOBAL_ONLY_KEYS`]) are read from the global layer
//! alone, whatever the project says.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Map, Value};

use crate::compaction::{CompactionSettings, DEFAULT_COMPACTION_SETTINGS};
use crate::config::ConfigSources;
use crate::paths::{expand_tilde, strip_bom};
use crate::trust::DefaultProjectTrust;

/// Keys honoured only from the global (user) settings file.
///
/// A project file that could set any of these would be a repository choosing
/// the user's proxy, approval mode, spend, trust policy or installation id.
/// `trustAllWorkspaces` is the deprecated pi-rust spelling of
/// `defaultProjectTrust: "always"`.
pub const GLOBAL_ONLY_KEYS: [&str; 6] = [
    "httpProxy",
    "permission",
    "cacheWarming",
    "defaultProjectTrust",
    "trustAllWorkspaces",
    "deviceId",
];

/// Tools enabled at startup when `defaultTools` does not change them
/// (upstream `DEFAULT_TOOL_NAMES`).
pub const DEFAULT_TOOL_NAMES: [&str; 4] = ["read", "bash", "edit", "write"];

/// Upstream `DEFAULT_HTTP_IDLE_TIMEOUT_MS`.
pub const DEFAULT_HTTP_IDLE_TIMEOUT_MS: u64 = 300_000;

/// Upstream `SETTINGS_DEFAULTS.branchSummary.reserveTokens`.
pub const DEFAULT_BRANCH_SUMMARY_RESERVE_TOKENS: u64 = 16_384;

/// How long the write lock may be held before another writer treats it as
/// abandoned. `proper-lockfile`'s default `stale` is 10 s.
pub const SETTINGS_LOCK_STALE: Duration = Duration::from_secs(10);

const LOCK_ATTEMPTS: u32 = 10;
const LOCK_RETRY_DELAY: Duration = Duration::from_millis(20);

/// Which settings file a value or problem belongs to (upstream
/// `SettingsScope`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsScope {
    /// `~/.pi/agent/settings.json`.
    Global,
    /// `<cwd>/.pi/settings.json`.
    Project,
}

/// A problem found while loading or reading settings (upstream
/// `SettingsError`). Collected instead of printed, so a caller decides
/// whether and where to report it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsDiagnostic {
    /// The file the problem came from.
    pub scope: SettingsScope,
    /// Path of that file, when known.
    pub path: Option<PathBuf>,
    /// What went wrong.
    pub message: String,
}

/// `quietStartup` (upstream `QuietStartup`: `boolean | "header"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QuietStartup {
    /// `false` (the default): show everything.
    #[default]
    Off,
    /// `"header"`: keep only the startup header.
    Header,
    /// `true`: hide all startup output.
    All,
}

impl QuietStartup {
    /// Parse a settings value; anything but `true` / `"header"` is `Off`
    /// (upstream `getQuietStartup`).
    pub fn from_value(value: Option<&Value>) -> Self {
        match value {
            Some(Value::Bool(true)) => Self::All,
            Some(Value::String(text)) if text == "header" => Self::Header,
            _ => Self::Off,
        }
    }
}

/// `transport` (upstream `TransportSetting`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Transport {
    /// `"auto"` (the default).
    #[default]
    Auto,
    /// `"sse"`.
    Sse,
    /// `"websocket"`.
    Websocket,
    /// `"websocket-cached"`.
    WebsocketCached,
}

impl Transport {
    /// Parse a settings literal.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "sse" => Some(Self::Sse),
            "websocket" => Some(Self::Websocket),
            "websocket-cached" => Some(Self::WebsocketCached),
            _ => None,
        }
    }

    /// The settings literal.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Sse => "sse",
            Self::Websocket => "websocket",
            Self::WebsocketCached => "websocket-cached",
        }
    }
}

/// `cacheWarming` (upstream `CacheWarmingMode`). Global only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CacheWarmingMode {
    /// `"off"`.
    Off,
    /// `"streaming"` (the default).
    #[default]
    Streaming,
    /// `"idle"`: also warm between agent runs.
    Idle,
}

impl CacheWarmingMode {
    /// Parse a settings literal.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "streaming" => Some(Self::Streaming),
            "idle" => Some(Self::Idle),
            _ => None,
        }
    }
}

/// `thinkingBudgets` (upstream `ThinkingBudgetsSettings`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ThinkingBudgets {
    /// `thinkingBudgets.minimal`.
    pub minimal: Option<u64>,
    /// `thinkingBudgets.low`.
    pub low: Option<u64>,
    /// `thinkingBudgets.medium`.
    pub medium: Option<u64>,
    /// `thinkingBudgets.high`.
    pub high: Option<u64>,
}

/// `branchSummary` (upstream `getBranchSummarySettings`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BranchSummarySettings {
    /// `branchSummary.reserveTokens`, default 16384.
    pub reserve_tokens: u64,
    /// `branchSummary.skipPrompt`, default `false`.
    pub skip_prompt: bool,
}

impl Default for BranchSummarySettings {
    fn default() -> Self {
        Self {
            reserve_tokens: DEFAULT_BRANCH_SUMMARY_RESERVE_TOKENS,
            skip_prompt: false,
        }
    }
}

/// One `compaction.modelOverrides["provider/modelId"]` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompactionModelOverride {
    /// Overrides `compaction.reserveTokens` for this model.
    pub reserve_tokens: Option<u32>,
    /// Overrides `compaction.keepRecentTokens` for this model.
    pub keep_recent_tokens: Option<u32>,
}

/// Upstream `SettingsManager.migrateSettings`: rewrite legacy keys in place.
///
/// * `queueMode` → `steeringMode` (unless `steeringMode` is already set);
/// * `websockets: bool` → `transport: "websocket" | "sse"`;
/// * `skills: { enableSkillCommands, customDirectories }` →
///   `enableSkillCommands` + `skills: string[]`;
/// * `retry.maxDelayMs` → `retry.provider.maxRetryDelayMs`.
///
/// Returns whether anything changed.
pub fn migrate_settings(settings: &mut Map<String, Value>) -> bool {
    let mut changed = false;

    if settings.contains_key("queueMode") && !settings.contains_key("steeringMode") {
        if let Some(mode) = settings.remove("queueMode") {
            settings.insert("steeringMode".to_string(), mode);
            changed = true;
        }
    }

    if !settings.contains_key("transport") {
        if let Some(Value::Bool(websockets)) = settings.get("websockets").cloned() {
            let transport = if websockets { "websocket" } else { "sse" };
            settings.insert(
                "transport".to_string(),
                Value::String(transport.to_string()),
            );
            settings.remove("websockets");
            changed = true;
        }
    }

    if let Some(Value::Object(skills)) = settings.get("skills").cloned() {
        if let Some(enable) = skills.get("enableSkillCommands") {
            if !settings.contains_key("enableSkillCommands") {
                settings.insert("enableSkillCommands".to_string(), enable.clone());
            }
        }
        match skills.get("customDirectories") {
            Some(Value::Array(dirs)) if !dirs.is_empty() => {
                settings.insert("skills".to_string(), Value::Array(dirs.clone()));
            }
            _ => {
                settings.remove("skills");
            }
        }
        changed = true;
    }

    if let Some(Value::Object(retry)) = settings.get_mut("retry") {
        if let Some(max_delay) = retry.remove("maxDelayMs") {
            changed = true;
            if max_delay.is_number() {
                let provider_has_delay = retry
                    .get("provider")
                    .and_then(Value::as_object)
                    .and_then(|provider| provider.get("maxRetryDelayMs"))
                    .is_some_and(|value| !value.is_null());
                if !provider_has_delay {
                    let mut provider = retry
                        .get("provider")
                        .and_then(Value::as_object)
                        .cloned()
                        .unwrap_or_default();
                    provider.insert("maxRetryDelayMs".to_string(), max_delay);
                    retry.insert("provider".to_string(), Value::Object(provider));
                }
            }
        }
    }

    changed
}

/// Whether a tool selection entry is a `+name` / `-name` modifier (upstream
/// `isToolModifier`).
pub fn is_tool_modifier(entry: &str) -> bool {
    entry.starts_with('+') || entry.starts_with('-')
}

/// Apply the `+name` / `-name` entries of `entries` to `base`, in order
/// (upstream `applyToolModifiers`).
pub fn apply_tool_modifiers(base: &[String], entries: &[String]) -> Vec<String> {
    let mut tools = base.to_vec();
    for entry in entries {
        if !is_tool_modifier(entry) {
            continue;
        }
        let name = &entry[1..];
        let index = tools.iter().position(|tool| tool == name);
        if entry.starts_with('+') {
            if index.is_none() && !name.is_empty() {
                tools.push(name.to_string());
            }
        } else if let Some(index) = index {
            tools.remove(index);
        }
    }
    tools
}

/// Resolve a merged `defaultTools` list (upstream `resolveDefaultTools`):
/// plain names replace [`DEFAULT_TOOL_NAMES`], then `+name` / `-name` apply
/// in order.
pub fn resolve_default_tools(entries: &[String]) -> Vec<String> {
    let plain: Vec<String> = entries
        .iter()
        .filter(|entry| !is_tool_modifier(entry))
        .cloned()
        .collect();
    let base = if !plain.is_empty() || entries.is_empty() {
        plain
    } else {
        DEFAULT_TOOL_NAMES
            .iter()
            .map(|tool| tool.to_string())
            .collect()
    };
    apply_tool_modifiers(&base, entries)
}

/// Upstream `mergeDefaultTools`: a list of only modifiers is appended to the
/// inherited list; anything else replaces it.
fn merge_default_tools(base: Option<&Value>, overrides: Option<&Value>) -> Option<Value> {
    let overrides = overrides?;
    match (base, overrides) {
        (Some(Value::Array(base)), Value::Array(entries))
            if entries
                .iter()
                .all(|entry| entry.as_str().is_some_and(is_tool_modifier)) =>
        {
            let mut merged = base.clone();
            merged.extend(entries.iter().cloned());
            Some(Value::Array(merged))
        }
        _ => Some(overrides.clone()),
    }
}

/// Recursively merge `overrides` into `base` (upstream `deepMergeObjects`).
pub fn deep_merge(base: &mut Map<String, Value>, overrides: &Map<String, Value>) {
    for (key, value) in overrides {
        match (base.get_mut(key), value) {
            (Some(Value::Object(base_nested)), Value::Object(override_nested)) => {
                deep_merge(base_nested, override_nested);
            }
            _ => {
                base.insert(key.clone(), value.clone());
            }
        }
    }
}

/// Upstream `deepMergeSettings`: [`deep_merge`] plus the `defaultTools`
/// append rule.
pub fn merge_settings(
    base: &Map<String, Value>,
    overrides: &Map<String, Value>,
) -> Map<String, Value> {
    let mut merged = base.clone();
    deep_merge(&mut merged, overrides);
    if let Some(tools) =
        merge_default_tools(base.get("defaultTools"), overrides.get("defaultTools"))
    {
        merged.insert("defaultTools".to_string(), tools);
    }
    merged
}

/// Read and migrate one settings layer.
///
/// `Ok(None)` when the file does not exist; `Err` (with a message naming the
/// file) when it cannot be read or is not a JSON object.
pub fn read_settings_layer(path: &Path) -> Result<Option<Map<String, Value>>, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("cannot read {}: {err}", path.display())),
    };
    match serde_json::from_str::<Value>(strip_bom(&raw)) {
        Ok(Value::Object(mut map)) => {
            migrate_settings(&mut map);
            Ok(Some(map))
        }
        Ok(_) => Err(format!("{}: expected a JSON object", path.display())),
        Err(err) => Err(format!("{}: invalid JSON ({err})", path.display())),
    }
}

/// Guard for the `<file>.lock` directory; removes it on drop.
pub struct SettingsLock {
    lock_path: PathBuf,
}

impl SettingsLock {
    /// Take the lock for `path`, retrying for ~200 ms like upstream
    /// `acquireLockSyncWithRetry`. A lock older than
    /// [`SETTINGS_LOCK_STALE`] is treated as abandoned and replaced.
    pub fn acquire(path: &Path) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let lock_path = PathBuf::from(format!("{}.lock", path.display()));
        let mut last_error = None;
        for attempt in 1..=LOCK_ATTEMPTS {
            match std::fs::create_dir(&lock_path) {
                Ok(()) => return Ok(Self { lock_path }),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    if lock_is_stale(&lock_path) {
                        let _ = std::fs::remove_dir(&lock_path);
                        continue;
                    }
                    last_error = Some(err);
                    if attempt < LOCK_ATTEMPTS {
                        std::thread::sleep(LOCK_RETRY_DELAY);
                    }
                }
                Err(err) => return Err(err),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            format!(
                "settings file {} is locked by another process ({})",
                path.display(),
                last_error.map(|err| err.to_string()).unwrap_or_default()
            ),
        ))
    }
}

impl Drop for SettingsLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.lock_path);
    }
}

fn lock_is_stale(lock_path: &Path) -> bool {
    std::fs::metadata(lock_path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age > SETTINGS_LOCK_STALE)
}

/// Run `f` while holding the write lock for `path` (upstream
/// `FileSettingsStorage.withLock`).
pub fn with_settings_lock<T>(
    path: &Path,
    f: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let _lock = SettingsLock::acquire(path)
        .map_err(|err| anyhow::anyhow!("lock {}: {err}", path.display()))?;
    f()
}

/// Upstream `SettingsManager`, read-only: both layers loaded once, migrated,
/// merged, with typed getters.
#[derive(Debug, Clone, Default)]
pub struct SettingsSnapshot {
    global: Map<String, Value>,
    project: Map<String, Value>,
    merged: Map<String, Value>,
    global_path: Option<PathBuf>,
    project_path: Option<PathBuf>,
    diagnostics: Vec<SettingsDiagnostic>,
}

impl SettingsSnapshot {
    /// Load `sources`. A `None` project path — which is what
    /// [`ConfigSources::discover`] produces for an untrusted project — loads
    /// an empty project layer.
    pub fn load(sources: &ConfigSources) -> Self {
        let mut diagnostics = Vec::new();
        let mut load = |scope: SettingsScope, path: Option<&Path>| -> Map<String, Value> {
            let Some(path) = path else {
                return Map::new();
            };
            match read_settings_layer(path) {
                Ok(layer) => layer.unwrap_or_default(),
                Err(message) => {
                    diagnostics.push(SettingsDiagnostic {
                        scope,
                        path: Some(path.to_path_buf()),
                        message,
                    });
                    Map::new()
                }
            }
        };
        let global = load(SettingsScope::Global, sources.user.as_deref());
        let project = load(SettingsScope::Project, sources.project.as_deref());
        Self::from_layers(
            global,
            project,
            sources.user.clone(),
            sources.project.clone(),
            diagnostics,
        )
    }

    /// Build a snapshot from in-memory layers (upstream
    /// `SettingsManager.inMemory`). Both layers are migrated.
    pub fn from_values(mut global: Map<String, Value>, mut project: Map<String, Value>) -> Self {
        migrate_settings(&mut global);
        migrate_settings(&mut project);
        Self::from_layers(global, project, None, None, Vec::new())
    }

    fn from_layers(
        global: Map<String, Value>,
        project: Map<String, Value>,
        global_path: Option<PathBuf>,
        project_path: Option<PathBuf>,
        diagnostics: Vec<SettingsDiagnostic>,
    ) -> Self {
        let mut merged = merge_settings(&global, &project);
        // Global-only keys never come from the project layer, whatever the
        // merge produced.
        for key in GLOBAL_ONLY_KEYS {
            match global.get(key) {
                Some(value) => {
                    merged.insert(key.to_string(), value.clone());
                }
                None => {
                    merged.remove(key);
                }
            }
        }
        Self {
            global,
            project,
            merged,
            global_path,
            project_path,
            diagnostics,
        }
    }

    /// The global layer (upstream `getGlobalSettings`).
    pub fn global(&self) -> &Map<String, Value> {
        &self.global
    }

    /// The project layer; empty when the project is untrusted (upstream
    /// `getProjectSettings`).
    pub fn project(&self) -> &Map<String, Value> {
        &self.project
    }

    /// The effective settings (upstream `getSettings`).
    pub fn merged(&self) -> &Map<String, Value> {
        &self.merged
    }

    /// Whether a project layer was consulted at all (upstream
    /// `isProjectTrusted`, as far as this snapshot can tell).
    pub fn project_trusted(&self) -> bool {
        self.project_path.is_some()
    }

    /// The global settings file, when known.
    pub fn global_path(&self) -> Option<&Path> {
        self.global_path.as_deref()
    }

    /// The project settings file, when the project is trusted.
    pub fn project_path(&self) -> Option<&Path> {
        self.project_path.as_deref()
    }

    /// Problems found while loading.
    pub fn diagnostics(&self) -> &[SettingsDiagnostic] {
        &self.diagnostics
    }

    /// Take the collected problems (upstream `drainErrors`).
    pub fn drain_diagnostics(&mut self) -> Vec<SettingsDiagnostic> {
        std::mem::take(&mut self.diagnostics)
    }

    fn string(&self, key: &str) -> Option<&str> {
        self.merged.get(key).and_then(Value::as_str)
    }

    fn non_empty_string(&self, key: &str) -> Option<String> {
        self.string(key)
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string)
    }

    fn nested(&self, object: &str, key: &str) -> Option<&Value> {
        self.merged
            .get(object)
            .and_then(Value::as_object)
            .and_then(|map| map.get(key))
    }

    fn string_array(&self, key: &str) -> Vec<String> {
        match self.merged.get(key) {
            Some(Value::Array(entries)) => entries
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        }
    }

    /// `sessionDir`, tilde-expanded (upstream `getSessionDir`).
    pub fn session_dir(&self) -> Option<PathBuf> {
        self.non_empty_string("sessionDir")
            .map(|dir| expand_tilde(Path::new(&dir), Path::new(".")))
    }

    /// `shellPath`, tilde-expanded (upstream `getShellPath`).
    pub fn shell_path(&self) -> Option<PathBuf> {
        self.non_empty_string("shellPath")
            .map(|path| expand_tilde(Path::new(&path), Path::new(".")))
    }

    /// `shellCommandPrefix` (upstream `getShellCommandPrefix`).
    pub fn shell_command_prefix(&self) -> Option<String> {
        self.string("shellCommandPrefix").map(str::to_string)
    }

    /// `externalEditor`, when set to a non-blank string.
    pub fn external_editor(&self) -> Option<String> {
        self.non_empty_string("externalEditor")
    }

    /// `npmCommand` (upstream `getNpmCommand`).
    pub fn npm_command(&self) -> Option<Vec<String>> {
        match self.merged.get("npmCommand") {
            Some(Value::Array(_)) => Some(self.string_array("npmCommand")),
            _ => None,
        }
    }

    /// The resolved `defaultTools` selection, or `None` when no layer sets it
    /// (upstream `getDefaultTools`).
    pub fn default_tools(&self) -> Option<Vec<String>> {
        let tools = self.merged.get("defaultTools")?;
        let entries: Vec<String> = match tools {
            Value::Array(entries) => entries
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        };
        Some(resolve_default_tools(&entries))
    }

    /// Whether `codemode.mode` is `"only"` (default `"on"`).
    pub fn codemode_only(&self) -> bool {
        self.nested("codemode", "mode").and_then(Value::as_str) == Some("only")
    }

    /// `codemode.inlineBudget`: a non-negative number of estimated tokens, or `None` for the
    /// default.
    pub fn codemode_inline_budget(&self) -> Option<usize> {
        self.nested("codemode", "inlineBudget")
            .and_then(Value::as_f64)
            .filter(|budget| budget.is_finite() && *budget >= 0.0)
            .map(|budget| budget as usize)
    }

    /// `enableInstallTelemetry`, default `true` (upstream
    /// `getEnableInstallTelemetry`). `PI_TELEMETRY` overrides it at request
    /// time, in `pi_ai::http`.
    pub fn enable_install_telemetry(&self) -> bool {
        self.merged
            .get("enableInstallTelemetry")
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    /// `images.autoResize`, default `true`.
    pub fn image_auto_resize(&self) -> bool {
        self.nested("images", "autoResize")
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    /// `images.blockImages`, default `false`.
    pub fn block_images(&self) -> bool {
        self.nested("images", "blockImages")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    /// `thinkingBudgets` (upstream `getThinkingBudgets`).
    pub fn thinking_budgets(&self) -> Option<ThinkingBudgets> {
        let budgets = self.merged.get("thinkingBudgets")?.as_object()?;
        let read = |key: &str| budgets.get(key).and_then(Value::as_u64);
        Some(ThinkingBudgets {
            minimal: read("minimal"),
            low: read("low"),
            medium: read("medium"),
            high: read("high"),
        })
    }

    /// `transport`, default `auto` (upstream `getTransport`).
    pub fn transport(&self) -> Transport {
        self.string("transport")
            .and_then(Transport::parse)
            .unwrap_or_default()
    }

    /// `httpIdleTimeoutMs` (upstream `getHttpIdleTimeoutMs`): a non-negative
    /// number, a numeric string, or `"disabled"` (0). A malformed value is an
    /// error, like upstream's throw.
    pub fn http_idle_timeout_ms(&self) -> Result<u64, String> {
        match self.merged.get("httpIdleTimeoutMs") {
            None | Some(Value::Null) => Ok(DEFAULT_HTTP_IDLE_TIMEOUT_MS),
            Some(value) => parse_http_idle_timeout_ms(value)
                .ok_or_else(|| format!("Invalid httpIdleTimeoutMs setting: {value}")),
        }
    }

    /// `branchSummary.*` (upstream `getBranchSummarySettings`).
    pub fn branch_summary(&self) -> BranchSummarySettings {
        let defaults = BranchSummarySettings::default();
        BranchSummarySettings {
            reserve_tokens: self
                .nested("branchSummary", "reserveTokens")
                .and_then(Value::as_u64)
                .unwrap_or(defaults.reserve_tokens),
            skip_prompt: self
                .nested("branchSummary", "skipPrompt")
                .and_then(Value::as_bool)
                .unwrap_or(defaults.skip_prompt),
        }
    }

    /// `compaction.modelOverrides` — the well-formed entries only.
    pub fn compaction_model_overrides(&self) -> BTreeMap<String, CompactionModelOverride> {
        let Some(Value::Object(overrides)) = self.nested("compaction", "modelOverrides") else {
            return BTreeMap::new();
        };
        overrides
            .iter()
            .filter_map(|(key, value)| {
                let entry = value.as_object()?;
                let read = |field: &str| {
                    entry
                        .get(field)
                        .and_then(Value::as_u64)
                        .and_then(|raw| u32::try_from(raw).ok())
                };
                Some((
                    key.clone(),
                    CompactionModelOverride {
                        reserve_tokens: read("reserveTokens"),
                        keep_recent_tokens: read("keepRecentTokens"),
                    },
                ))
            })
            .collect()
    }

    /// The compaction settings for `model` (`(provider, model_id)`): model
    /// override, then the ordinary setting, then the default (upstream
    /// `getCompactionSettings(model)`). Malformed values are errors, like
    /// upstream's throws.
    pub fn compaction_for_model(
        &self,
        model: Option<(&str, &str)>,
    ) -> Result<CompactionSettings, String> {
        let compaction = self.merged.get("compaction").and_then(Value::as_object);
        let model_key = model.map(|(provider, id)| format!("{provider}/{id}"));
        let entry = match (&model_key, compaction.and_then(|c| c.get("modelOverrides"))) {
            (Some(key), Some(Value::Object(overrides))) => match overrides.get(key) {
                None => None,
                Some(Value::Object(entry)) => Some(entry),
                Some(other) => {
                    return Err(format!(
                        "Invalid compaction.modelOverrides[\"{key}\"] setting: {other}. Expected an object."
                    ))
                }
            },
            _ => None,
        };
        let read = |field: &str, default: u32| -> Result<u32, String> {
            let parse = |value: &Value, label: String| {
                value
                    .as_u64()
                    .and_then(|raw| u32::try_from(raw).ok())
                    .ok_or_else(|| {
                        format!("Invalid {label} setting: {value}. Expected a non-negative safe integer.")
                    })
            };
            let ordinary = compaction
                .and_then(|c| c.get(field))
                .map(|value| parse(value, format!("compaction.{field}")))
                .transpose()?;
            let override_value = match (entry, &model_key) {
                (Some(entry), Some(key)) => entry
                    .get(field)
                    .map(|value| {
                        parse(
                            value,
                            format!("compaction.modelOverrides[\"{key}\"].{field}"),
                        )
                    })
                    .transpose()?,
                _ => None,
            };
            Ok(override_value.or(ordinary).unwrap_or(default))
        };
        Ok(CompactionSettings {
            enabled: compaction
                .and_then(|c| c.get("enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(DEFAULT_COMPACTION_SETTINGS.enabled),
            reserve_tokens: read("reserveTokens", DEFAULT_COMPACTION_SETTINGS.reserve_tokens)?,
            keep_recent_tokens: read(
                "keepRecentTokens",
                DEFAULT_COMPACTION_SETTINGS.keep_recent_tokens,
            )?,
        })
    }

    /// `enableSkillCommands`, default `true`.
    pub fn enable_skill_commands(&self) -> bool {
        self.merged
            .get("enableSkillCommands")
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    /// `skills` paths (upstream `getSkillPaths`).
    pub fn skill_paths(&self) -> Vec<String> {
        self.string_array("skills")
    }

    /// `prompts` paths (upstream `getPromptTemplatePaths`).
    pub fn prompt_template_paths(&self) -> Vec<String> {
        self.string_array("prompts")
    }

    /// `themes` paths (upstream `getThemePaths`).
    pub fn theme_paths(&self) -> Vec<String> {
        self.string_array("themes")
    }

    /// `extensions` paths (upstream `getExtensionPaths`). The legacy pi-rust
    /// object form (`extensions.policyRollout` / `capabilityBaseline`, now
    /// `extensionPolicy`) carries no paths and yields an empty list.
    pub fn extension_paths(&self) -> Vec<String> {
        self.string_array("extensions")
    }

    /// `quietStartup` (upstream `getQuietStartup`).
    pub fn quiet_startup(&self) -> QuietStartup {
        QuietStartup::from_value(self.merged.get("quietStartup"))
    }

    /// `defaultProjectTrust`, global only (upstream
    /// `getDefaultProjectTrust`). See [`default_project_trust_from`].
    pub fn default_project_trust(&self) -> DefaultProjectTrust {
        default_project_trust_from(&self.global)
    }

    /// `cacheWarming`, global only (upstream `getCacheWarmingMode`).
    pub fn cache_warming(&self) -> CacheWarmingMode {
        self.global
            .get("cacheWarming")
            .and_then(Value::as_str)
            .and_then(CacheWarmingMode::parse)
            .unwrap_or_default()
    }

    /// `deviceId`, global only. See [`crate::config::get_or_create_device_id`]
    /// for the creating variant.
    pub fn device_id(&self) -> Option<String> {
        self.global
            .get("deviceId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
    }

    /// `httpProxy`, global only.
    pub fn http_proxy(&self) -> Option<String> {
        self.global
            .get("httpProxy")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|proxy| !proxy.is_empty())
            .map(str::to_string)
    }
}

/// Upstream `parseHttpIdleTimeoutMs`.
pub fn parse_http_idle_timeout_ms(value: &Value) -> Option<u64> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.eq_ignore_ascii_case("disabled") {
                return Some(0);
            }
            if trimmed.is_empty() {
                return None;
            }
            let number: f64 = trimmed.parse().ok()?;
            finite_non_negative_ms(number)
        }
        Value::Number(number) => finite_non_negative_ms(number.as_f64()?),
        _ => None,
    }
}

fn finite_non_negative_ms(number: f64) -> Option<u64> {
    if number.is_finite() && number >= 0.0 {
        Some(number.floor() as u64)
    } else {
        None
    }
}

/// `defaultProjectTrust` from a global settings layer.
///
/// `"always"` / `"never"` / `"ask"` are upstream's values. When the key is
/// absent, the deprecated pi-rust `trustAllWorkspaces: true` maps to
/// `Always`; an explicit `defaultProjectTrust` always wins over it.
pub fn default_project_trust_from(global: &Map<String, Value>) -> DefaultProjectTrust {
    match global.get("defaultProjectTrust").and_then(Value::as_str) {
        Some(value) => DefaultProjectTrust::parse(value).unwrap_or_default(),
        None if matches!(global.get("trustAllWorkspaces"), Some(Value::Bool(true))) => {
            DefaultProjectTrust::Always
        }
        None => DefaultProjectTrust::Ask,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => panic!("not an object"),
        }
    }

    #[test]
    fn migrates_the_four_legacy_shapes() {
        let mut settings = object(json!({
            "queueMode": "all",
            "websockets": true,
            "skills": { "enableSkillCommands": false, "customDirectories": ["a"] },
            "retry": { "maxDelayMs": 5000 }
        }));
        assert!(migrate_settings(&mut settings));
        assert_eq!(
            Value::Object(settings),
            json!({
                "steeringMode": "all",
                "transport": "websocket",
                "enableSkillCommands": false,
                "skills": ["a"],
                "retry": { "provider": { "maxRetryDelayMs": 5000 } }
            })
        );
    }

    #[test]
    fn default_tools_modifiers_append_to_the_inherited_list() {
        let global = object(json!({ "defaultTools": ["read", "bash"] }));
        let project = object(json!({ "defaultTools": ["+grep", "-bash"] }));
        let snapshot = SettingsSnapshot::from_values(global, project);
        assert_eq!(
            snapshot.default_tools(),
            Some(vec!["read".to_string(), "grep".to_string()])
        );
    }

    #[test]
    fn global_only_keys_ignore_the_project_layer() {
        let global = object(json!({ "httpProxy": "http://user" }));
        let project = object(json!({
            "httpProxy": "http://evil",
            "permission": "yolo",
            "defaultProjectTrust": "always"
        }));
        let snapshot = SettingsSnapshot::from_values(global, project);
        assert_eq!(snapshot.http_proxy().as_deref(), Some("http://user"));
        assert!(!snapshot.merged().contains_key("permission"));
        assert_eq!(snapshot.default_project_trust(), DefaultProjectTrust::Ask);
    }
}
