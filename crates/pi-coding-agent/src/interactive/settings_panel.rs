//! `/settings` — the settings panel (upstream
//! `components/settings-selector.ts`, `settings-submenu.ts` and the
//! `interactive-mode.ts` settings callbacks, v1.3.0).
//!
//! Every upstream row is present with upstream's id, label, description,
//! values and settings key. A change is applied to the running session where
//! this build has the subsystem, and always persisted to the user settings
//! file. Rows whose subsystem does not exist in the Rust port yet still
//! persist and say so in the transcript ("saved; no effect in this build
//! yet"), so the value is ready when the subsystem lands and a TS install
//! sharing the same `settings.json` sees it.
//!
//! The three submenus are driven from here: the App draws the active
//! [`SelectSubmenu`] / nested [`SettingsList`] in place of the main list and
//! reports what happened as [`SubmenuEvent`]s; this module owns the state
//! machine (theme single/automatic mode with live preview, the two-step
//! per-model thinking picker, the warnings list).

use std::collections::BTreeMap;
use std::sync::Arc;

use pi_agent_core::{Agent, QueueMode, ThinkingLevel};
use pi_tui::app::App;
use pi_tui::settings::{
    SelectSubmenu, SettingItem, SettingsList, SettingsSubmenu, SubmenuEvent, SubmenuItem,
};
use pi_tui::theme::{parse_auto_theme_setting, TerminalTheme, SYSTEM_THEME_NAME};
use serde_json::{Map, Value};
use tokio::sync::Mutex as AsyncMutex;

use super::{sorted_models_available, InteractiveOptions};
use crate::config::{self, ConfigSources, FullscreenExitOutput};
use crate::settings::{QuietStartup, SettingsSnapshot};

/// What a settings change asks of the agent, which the synchronous drain
/// cannot lock; [`apply_agent_effects`] applies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentEffect {
    /// `steeringMode` changed.
    SteeringMode(QueueMode),
    /// `followUpMode` changed.
    FollowUpMode(QueueMode),
    /// A per-model thinking override was set (`Some`) or removed (`None`).
    ModelThinking {
        /// Provider id.
        provider: String,
        /// Model id.
        model: String,
        /// The new override.
        level: Option<ThinkingLevel>,
    },
}

/// Which submenu is open, and the theme submenu's working state.
#[derive(Debug, Default)]
pub struct SettingsPanelState {
    active: Active,
    theme: ThemeMenu,
    /// `(provider, model id)` of the session's model, refreshed by the
    /// driver before each drain ([`note_current_model`]).
    current_model: Option<(String, String)>,
}

/// Record the session's current model for the per-model thinking submenu,
/// which lists it first (upstream sorts `currentModel` to the top).
pub(super) fn note_current_model(options: &mut InteractiveOptions, provider: &str, id: &str) {
    options.pickers.settings_panel.current_model = Some((provider.to_string(), id.to_string()));
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
enum Active {
    #[default]
    None,
    ThemeSingle,
    ThemeAutomatic,
    ThemePick {
        light: bool,
    },
    Warnings,
    ModelStep,
    LevelStep {
        model: String,
    },
}

#[derive(Debug, Default, Clone)]
struct ThemeMenu {
    original: String,
    automatic: bool,
    single: String,
    light: String,
    dark: String,
    terminal_light: bool,
    available: Vec<String>,
}

impl ThemeMenu {
    fn automatic_setting(&self) -> String {
        format!("{}/{}", self.light, self.dark)
    }

    fn setting(&self) -> String {
        if self.automatic {
            self.automatic_setting()
        } else {
            self.single.clone()
        }
    }

    fn active_automatic(&self) -> String {
        if self.terminal_light {
            self.light.clone()
        } else {
            self.dark.clone()
        }
    }
}

const AUTOMATIC_THEME_VALUE: &str = "/";
const CLEAR_OVERRIDE_VALUE: &str = "__clear__";
const NO_MODELS_VALUE: &str = "__none__";
const HTTP_IDLE_TIMEOUT_CHOICES: [(&str, u64); 5] = [
    ("30 sec", 30_000),
    ("1 min", 60_000),
    ("2 min", 120_000),
    ("5 min", 300_000),
    ("disabled", 0),
];
const DEFAULT_PROJECT_TRUST_LABELS: [(&str, &str); 3] = [
    ("ask", "Ask"),
    ("always", "Always trust"),
    ("never", "Never trust"),
];

fn boolean(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

fn format_http_idle_timeout(timeout_ms: u64) -> String {
    HTTP_IDLE_TIMEOUT_CHOICES
        .iter()
        .find(|(_, ms)| *ms == timeout_ms)
        .map(|(label, _)| label.to_string())
        .unwrap_or_else(|| format!("{} sec", timeout_ms as f64 / 1000.0))
}

/// Read helpers over the merged settings (upstream `SettingsManager`
/// getters with `SETTINGS_DEFAULTS`).
struct Reader<'a> {
    snapshot: &'a SettingsSnapshot,
}

impl Reader<'_> {
    fn value(&self, path: &str) -> Option<&Value> {
        let mut parts = path.split('.');
        let mut current = self.snapshot.merged().get(parts.next()?)?;
        for part in parts {
            current = current.as_object()?.get(part)?;
        }
        Some(current)
    }

    fn bool(&self, path: &str, default: bool) -> bool {
        self.value(path).and_then(Value::as_bool).unwrap_or(default)
    }

    fn string(&self, path: &str, allowed: &[&str], default: &str) -> String {
        self.value(path)
            .and_then(Value::as_str)
            .filter(|value| allowed.contains(value))
            .unwrap_or(default)
            .to_string()
    }

    fn number(&self, path: &str, default: u64) -> u64 {
        self.value(path).and_then(Value::as_u64).unwrap_or(default)
    }
}

fn model_thinking_overrides(snapshot: &SettingsSnapshot) -> BTreeMap<String, String> {
    snapshot
        .merged()
        .get("modelThinkingLevels")
        .and_then(Value::as_object)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

fn overrides_summary(count: usize) -> String {
    if count == 0 {
        "none".to_string()
    } else {
        format!("{count} configured")
    }
}

/// The `theme` row's value: the stored setting, else the active theme's
/// name, else `system` (upstream `getThemeSelection`).
fn current_theme_setting(app: &App, snapshot: &SettingsSnapshot) -> String {
    snapshot
        .merged()
        .get("theme")
        .and_then(Value::as_str)
        .filter(|theme| !theme.is_empty())
        .map(str::to_string)
        .or_else(|| app.theme().name().map(str::to_string))
        .unwrap_or_else(|| SYSTEM_THEME_NAME.to_string())
}

/// Build and open the `/settings` modal (upstream
/// `SettingsSelectorComponent`).
pub(super) fn open_settings(app: &mut App, options: &InteractiveOptions, sources: &ConfigSources) {
    let snapshot = config::load_settings(sources);
    let read = Reader {
        snapshot: &snapshot,
    };
    let ui = config::load_ui_settings(sources);
    let (steering, follow_up) = config::load_queue_modes(sources);
    let follow_up_key = pi_tui::keybindings::key_text_or("app.message.followUp", "Alt+Enter");
    let cycle_thinking_key = pi_tui::keybindings::key_text_or("app.thinking.cycle", "Shift+Tab");
    let quiet = match snapshot.quiet_startup() {
        QuietStartup::Off => "false",
        QuietStartup::Header => "header",
        QuietStartup::All => "true",
    };
    let trust = snapshot.default_project_trust().as_str();
    let trust_label = DEFAULT_PROJECT_TRUST_LABELS
        .iter()
        .find(|(value, _)| *value == trust)
        .map_or("Ask", |(_, label)| label);
    let http_idle = format_http_idle_timeout(
        snapshot
            .http_idle_timeout_ms()
            .unwrap_or(crate::settings::DEFAULT_HTTP_IDLE_TIMEOUT_MS),
    );
    let cache_warming = read.string("cacheWarming", &["off", "streaming", "idle"], "streaming");
    let wheel = match read.value("fullscreenWheelScrollLines") {
        Some(Value::Number(n)) if n.as_u64().is_some_and(|n| n >= 1) => n.to_string(),
        _ => "auto".to_string(),
    };
    let mut wheel_values: Vec<String> = vec!["auto".to_string()];
    let mut numeric: Vec<u64> = vec![1, 2, 3, 5, 10];
    if let Ok(current) = wheel.parse::<u64>() {
        numeric.push(current);
    }
    numeric.sort_unstable();
    numeric.dedup();
    wheel_values.extend(numeric.iter().map(u64::to_string));
    let image_width = read.number("terminal.imageWidthCells", 60).to_string();
    let overrides = model_thinking_overrides(&snapshot);

    let mut items = vec![SettingItem::new("autocompact", "Auto-compact")
        .with_description("Automatically compact context when it gets too large")
        .with_values(["true", "false"], boolean(options.compaction.enabled))];
    if pi_tui::terminal::capabilities::image_protocol_supported().is_some() {
        items.push(
            SettingItem::new("show-images", "Show images")
                .with_description("Render images inline in terminal")
                .with_values(
                    ["true", "false"],
                    boolean(read.bool("terminal.showImages", true)),
                ),
        );
        items.push(
            SettingItem::new("image-width-cells", "Image width")
                .with_description("Preferred inline image width in terminal cells")
                .with_values(["60", "80", "120"], image_width),
        );
    }
    items.extend([
        SettingItem::new("auto-resize-images", "Auto-resize images")
            .with_description("Resize large images to 2000x2000 max for better model compatibility")
            .with_values(["true", "false"], boolean(snapshot.image_auto_resize())),
        SettingItem::new("block-images", "Block images")
            .with_description("Prevent images from being sent to LLM providers")
            .with_values(["true", "false"], boolean(snapshot.block_images())),
        SettingItem::new("skill-commands", "Skill commands")
            .with_description("Register skills as /skill:name commands")
            .with_values(["true", "false"], boolean(snapshot.enable_skill_commands())),
        SettingItem::new("show-hardware-cursor", "Show hardware cursor")
            .with_description("Use the terminal cursor instead of Pi's drawn cursor")
            .with_values(
                ["true", "false"],
                boolean(read.bool(
                    "showHardwareCursor",
                    std::env::var("PI_HARDWARE_CURSOR").as_deref() == Ok("1"),
                )),
            ),
        SettingItem::new("editor-padding", "Editor padding")
            .with_description("Horizontal padding for input editor (0-3)")
            .with_values(
                ["0", "1", "2", "3"],
                read.number("editorPaddingX", 0).min(3).to_string(),
            ),
        SettingItem::new("output-padding", "Output padding")
            .with_description("Horizontal padding for messages, tool output, and command output")
            .with_values(
                ["0", "1"],
                if read.number("outputPad", 1) == 0 {
                    "0"
                } else {
                    "1"
                },
            ),
        SettingItem::new("autocomplete-max-visible", "Autocomplete max items")
            .with_description("Max visible items in autocomplete dropdown (3-20)")
            .with_values(
                ["3", "5", "7", "10", "15", "20"],
                app.autocomplete_max_visible().to_string(),
            ),
        SettingItem::new("clear-on-shrink", "Clear on shrink")
            .with_description("Clear empty rows when content shrinks (may cause flicker)")
            .with_values(
                ["true", "false"],
                boolean(read.bool("terminal.clearOnShrink", false)),
            ),
        SettingItem::new("terminal-progress", "Terminal progress")
            .with_description("Show OSC 9;4 progress indicators in the terminal tab bar")
            .with_values(
                ["true", "false"],
                boolean(read.bool("terminal.showTerminalProgress", false)),
            ),
        SettingItem::new("steering-mode", "Steering mode")
            .with_description(
                "Enter while streaming queues steering messages. 'one-at-a-time': deliver one, wait for response. 'all': deliver all at once.",
            )
            .with_values(["one-at-a-time", "all"], steering.as_str()),
        SettingItem::new("follow-up-mode", "Follow-up mode")
            .with_description(format!(
                "{follow_up_key} queues follow-up messages until agent stops. 'one-at-a-time': deliver one, wait for response. 'all': deliver all at once."
            ))
            .with_values(["one-at-a-time", "all"], follow_up.as_str()),
        SettingItem::new("transport", "Transport")
            .with_description("Preferred transport for providers that support multiple transports")
            .with_values(
                ["sse", "websocket", "websocket-cached", "auto"],
                snapshot.transport().as_str(),
            ),
        SettingItem::new("share-destination", "Session share destination")
            .with_description(
                "Where to upload sessions with /share (auto prefers Radius when authenticated, otherwise GitHub Gist)",
            )
            .with_values(
                ["auto", "gist", "radius"],
                read.string("sessionShareDestination", &["auto", "gist", "radius"], "auto"),
            ),
        SettingItem::new("http-idle-timeout", "HTTP idle timeout")
            .with_description(
                "Maximum idle gap while waiting for HTTP headers or body chunks. Disable for local models that pause longer than five minutes.",
            )
            .with_values(HTTP_IDLE_TIMEOUT_CHOICES.map(|(label, _)| label), http_idle),
        SettingItem::new("cache-warming-mode", "Cache warming")
            .with_description(
                "off; streaming while the agent runs; idle also between runs while continuation stays profitable",
            )
            .with_values(["off", "streaming", "idle"], cache_warming),
        SettingItem::new("hide-thinking", "Hide thinking")
            .with_description("Hide thinking blocks in assistant responses")
            .with_values(["true", "false"], boolean(!app.thinking_visible())),
        SettingItem::new("mermaid-rendering", "Mermaid diagrams")
            .with_description("Render Mermaid code blocks as Unicode diagrams")
            .with_values(
                ["off", "final", "streaming"],
                read.string("markdown.mermaid", &["off", "final"], "streaming"),
            ),
        SettingItem::new("cache-miss-notices", "Cache miss notices")
            .with_description("Show transcript notices for cache costs and provider recovery diagnostics")
            .with_values(
                ["true", "false"],
                boolean(read.bool("showCacheMissNotices", false)),
            ),
        SettingItem::new("collapse-changelog", "Collapse changelog")
            .with_description("Show condensed changelog after updates")
            .with_values(
                ["true", "false"],
                boolean(read.bool("collapseChangelog", false)),
            ),
        SettingItem::new("quiet-startup", "Quiet startup")
            .with_description(
                "Disable verbose printing at startup (header: keep only the startup header)",
            )
            .with_values(["true", "header", "false"], quiet),
        SettingItem::new("install-telemetry", "Install telemetry")
            .with_description("Send an anonymous version/update ping after changelog-detected updates")
            .with_values(
                ["true", "false"],
                boolean(read.bool("enableInstallTelemetry", true)),
            ),
        SettingItem::new("default-project-trust", "Default project trust")
            .with_description(
                "Fallback behavior when no extension or saved trust decision decides project trust",
            )
            .with_values(DEFAULT_PROJECT_TRUST_LABELS.map(|(_, label)| label), trust_label),
        SettingItem::new("double-escape-action", "Double-escape action")
            .with_description("Action when pressing Escape twice with empty editor")
            .with_values(
                ["tree", "fork", "none"],
                read.string("doubleEscapeAction", &["tree", "fork", "none"], "tree"),
            ),
        SettingItem::new("tree-filter-mode", "Tree filter mode")
            .with_description("Default filter when opening /tree")
            .with_values(
                ["default", "no-tools", "user-only", "labeled-only", "all"],
                read.string(
                    "treeFilterMode",
                    &["default", "no-tools", "user-only", "labeled-only", "all"],
                    "default",
                ),
            ),
        {
            let mut item = SettingItem::new("warnings", "Warnings")
                .with_description("Enable or disable individual warnings");
            item.current_value = "configure".to_string();
            item
        },
        {
            let mut item = SettingItem::new("model-thinking", "Default thinking level per model")
                .with_description(format!(
                    "Override the default thinking level for specific models. {cycle_thinking_key} cycles in-session."
                ));
            item.current_value = overrides_summary(overrides.len());
            item
        },
        SettingItem::new("tui-mode", "TUI mode")
            .with_description("Interface layout; regular mode uses the terminal's normal scrollback")
            .with_values(
                ["regular", "fullscreen"],
                read.string("tuiMode", &["regular", "fullscreen"], "fullscreen"),
            ),
        SettingItem::new("fullscreen-exit-output", "Fullscreen exit output")
            .with_description(
                "Print the transcript or only a session resume hint when exiting fullscreen mode",
            )
            .with_values(["transcript", "resume-hint"], ui.fullscreen_exit_output.as_str()),
        SettingItem::new("fullscreen-scrollbar", "Fullscreen scrollbar")
            .with_description("Scrollbar behavior in fullscreen mode; has no effect in regular mode")
            .with_values(
                ["auto", "always", "hidden"],
                read.string("fullscreenScrollbar", &["auto", "always", "hidden"], "auto"),
            ),
        SettingItem::new("fullscreen-copy-on-select", "Fullscreen copy on select")
            .with_description(format!(
                "Automatically copy selected text in fullscreen mode; disable to copy selections with {}",
                pi_tui::keybindings::key_text_or("app.message.copy", "Ctrl+X")
            ))
            .with_values(["true", "false"], boolean(app.copy_on_select())),
        SettingItem::new("fullscreen-wheel-scroll-lines", "Fullscreen wheel scrolling")
            .with_description(
                "Lines per mouse-wheel event in fullscreen mode; 'auto' speeds up fast wheel spins where the terminal does not",
            )
            .with_values(wheel_values, wheel),
        {
            let mut item =
                SettingItem::new("theme", "Theme").with_description("Color theme for the interface");
            item.current_value = current_theme_setting(app, &snapshot);
            item
        },
    ]);

    app.open_settings(SettingsList::new(items, 10).searchable(true));
}

/// Apply everything the settings modal queued: value changes (upstream
/// `onChange`), submenu activations and submenu interactions. Returns the
/// agent-side effects for [`apply_agent_effects`].
pub(super) fn drain_settings_changes(
    app: &mut App,
    options: &mut InteractiveOptions,
    sources: &ConfigSources,
) -> Vec<AgentEffect> {
    let mut effects = Vec::new();
    while let Some((id, value)) = app.take_pending_setting_change() {
        effects.extend(apply_setting_change(app, options, sources, &id, &value));
    }
    if let Some(id) = app.take_pending_setting_activation() {
        open_submenu(app, options, sources, &id);
    }
    for event in app.take_settings_submenu_events() {
        handle_submenu_event(app, options, sources, event, &mut effects);
    }
    effects
}

/// Apply the agent-side effects of a settings change: queue modes and the
/// current model's thinking level (upstream `session.setSteeringMode`,
/// `onModelThinkingLevelChange`).
pub(super) async fn apply_agent_effects(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    sources: &ConfigSources,
    effects: Vec<AgentEffect>,
) {
    if effects.is_empty() {
        return;
    }
    let mut agent = agent.lock().await;
    for effect in effects {
        match effect {
            AgentEffect::SteeringMode(mode) => agent.set_steering_mode(mode),
            AgentEffect::FollowUpMode(mode) => agent.set_follow_up_mode(mode),
            AgentEffect::ModelThinking {
                provider,
                model,
                level,
            } => {
                let current = agent.model();
                if current.provider.0 != provider || current.id != model {
                    continue;
                }
                let supports = crate::thinking::model_supports_thinking(current);
                let level = level.unwrap_or_else(|| config::load_default_thinking_level(sources));
                let level = crate::thinking::clamp_thinking_level(supports, level);
                agent.set_thinking_level(level);
                app.set_thinking_level(level);
            }
        }
    }
}

fn save(
    app: &mut App,
    sources: &ConfigSources,
    key: &str,
    value: Value,
    applied: &str,
    note: &str,
) {
    match config::save_user_setting(sources, key, value) {
        Ok(path) => app.info(format!(
            "/settings: {applied}{note} (saved to {})",
            path.display()
        )),
        Err(err) => app.info(format!(
            "/settings: {applied}{note}, but saving to settings.json failed: {err}"
        )),
    }
}

/// Push `terminal.showImages` (default `true`) and `terminal.imageWidthCells`
/// (default `60`) into `pi-tui`'s inline-image settings, which the `Image`
/// component reads at render time. Called at startup
/// ([`super::apply_startup_ui_settings`]); `/settings` changes apply the same
/// values directly.
pub(super) fn apply_inline_image_settings(snapshot: &SettingsSnapshot) {
    pi_tui::set_image_transcoder(Some(crate::image::transcode_base64_to_png));
    let read = Reader { snapshot };
    pi_tui::set_inline_image_settings(pi_tui::InlineImageSettings {
        show_images: read.bool("terminal.showImages", true),
        width_cells: u32::try_from(read.number("terminal.imageWidthCells", 60).max(1))
            .unwrap_or(u32::MAX),
    });
}

/// Apply `editorPaddingX` (0..=3), `outputPad` (0 or 1) and
/// `terminal.showTerminalProgress` from the settings to the App, with the
/// same clamps as upstream's `SettingsManager` getters.
pub(super) fn apply_display_settings(app: &mut App, snapshot: &SettingsSnapshot) {
    let read = Reader { snapshot };
    app.set_editor_padding_x(read.number("editorPaddingX", 0).min(3) as u16);
    app.set_output_pad(u16::from(read.number("outputPad", 1) != 0));
    app.set_terminal_progress_enabled(read.bool("terminal.showTerminalProgress", false));
}

/// Persisted, but nothing in this build reads it yet.
const NO_EFFECT: &str = " (saved; no effect in this build yet)";
/// Read once at startup.
const NEXT_START: &str = " (applies from the next start)";

/// Apply one `/settings` value change (upstream `onChange(id, newValue)` and
/// the matching `interactive-mode.ts` callback).
pub(super) fn apply_setting_change(
    app: &mut App,
    options: &mut InteractiveOptions,
    sources: &ConfigSources,
    id: &str,
    value: &str,
) -> Option<AgentEffect> {
    let flag = value == "true";
    let mut effect = None;
    let (key, json, note): (&str, Value, &str) = match id {
        "autocompact" => {
            options.compaction.enabled = flag;
            app.set_status_auto_compact(flag);
            ("compaction.enabled", Value::Bool(flag), "")
        }
        "show-images" => {
            pi_tui::set_inline_image_settings(pi_tui::InlineImageSettings {
                show_images: flag,
                ..pi_tui::inline_image_settings()
            });
            ("terminal.showImages", Value::Bool(flag), "")
        }
        "image-width-cells" => {
            let width = value.parse::<u64>().unwrap_or(60).max(1);
            pi_tui::set_inline_image_settings(pi_tui::InlineImageSettings {
                width_cells: u32::try_from(width).unwrap_or(u32::MAX),
                ..pi_tui::inline_image_settings()
            });
            ("terminal.imageWidthCells", Value::from(width), "")
        }
        "auto-resize-images" => ("images.autoResize", Value::Bool(flag), ""),
        "block-images" => ("images.blockImages", Value::Bool(flag), ""),
        "skill-commands" => ("enableSkillCommands", Value::Bool(flag), NEXT_START),
        "show-hardware-cursor" => {
            options.screen.show_hardware_cursor = flag;
            ("showHardwareCursor", Value::Bool(flag), "")
        }
        "editor-padding" => {
            let padding = value.parse::<u64>().unwrap_or(0).min(3);
            app.set_editor_padding_x(padding as u16);
            ("editorPaddingX", Value::from(padding), "")
        }
        "output-padding" => {
            let padding = u64::from(value != "0");
            app.set_output_pad(padding as u16);
            ("outputPad", Value::from(padding), "")
        }
        // Stored as a number and clamped by the editor's own setter, so the
        // transcript reports the effective value.
        "autocomplete-max-visible" => {
            let Ok(rows) = value.parse::<usize>() else {
                app.info(format!(
                    "/settings: autocompleteMaxVisible must be a number (got {value:?})"
                ));
                return None;
            };
            app.set_autocomplete_max_visible(rows);
            let effective = app.autocomplete_max_visible();
            let note = if effective == rows {
                ""
            } else {
                " (clamped to 3-20)"
            };
            save(
                app,
                sources,
                "autocompleteMaxVisible",
                Value::from(effective as u64),
                &format!("autocomplete max items → {effective}"),
                note,
            );
            return None;
        }
        "clear-on-shrink" => {
            options.screen.clear_on_shrink = flag;
            ("terminal.clearOnShrink", Value::Bool(flag), "")
        }
        "terminal-progress" => {
            app.set_terminal_progress_enabled(flag);
            ("terminal.showTerminalProgress", Value::Bool(flag), "")
        }
        "steering-mode" | "follow-up-mode" => {
            let Some(mode) = QueueMode::parse(value) else {
                app.info(format!("/settings: unknown queue mode {value:?}"));
                return None;
            };
            let key = if id == "steering-mode" {
                effect = Some(AgentEffect::SteeringMode(mode));
                "steeringMode"
            } else {
                effect = Some(AgentEffect::FollowUpMode(mode));
                "followUpMode"
            };
            (key, Value::String(mode.as_str().to_string()), "")
        }
        "transport" => ("transport", Value::String(value.to_string()), NO_EFFECT),
        "share-destination" => (
            "sessionShareDestination",
            Value::String(value.to_string()),
            "",
        ),
        "http-idle-timeout" => {
            let Some((_, ms)) = HTTP_IDLE_TIMEOUT_CHOICES
                .iter()
                .find(|(label, _)| *label == value)
            else {
                return None;
            };
            ("httpIdleTimeoutMs", Value::from(*ms), NEXT_START)
        }
        "cache-warming-mode" => {
            // Applies at once: reconciles an active warming run.
            if let (Some(warming), Some(mode)) = (
                options.cache_warming.as_ref(),
                crate::settings::CacheWarmingMode::parse(value),
            ) {
                warming.set_mode(mode);
            }
            ("cacheWarming", Value::String(value.to_string()), "")
        }
        // `hideThinkingBlock` is the inverse of the App's "thinking visible".
        "hide-thinking" => {
            app.set_thinking_visible(!flag);
            ("hideThinkingBlock", Value::Bool(flag), "")
        }
        "mermaid-rendering" => (
            "markdown.mermaid",
            Value::String(value.to_string()),
            NO_EFFECT,
        ),
        "cache-miss-notices" => ("showCacheMissNotices", Value::Bool(flag), NO_EFFECT),
        "collapse-changelog" => ("collapseChangelog", Value::Bool(flag), NEXT_START),
        // Upstream only persists; the header was already laid out and
        // `--no-header` must keep winning.
        "quiet-startup" => {
            let json = match value {
                "header" => Value::String("header".to_string()),
                other => Value::Bool(other == "true"),
            };
            ("quietStartup", json, NEXT_START)
        }
        "install-telemetry" => ("enableInstallTelemetry", Value::Bool(flag), NO_EFFECT),
        "default-project-trust" => {
            let Some((trust, _)) = DEFAULT_PROJECT_TRUST_LABELS
                .iter()
                .find(|(_, label)| *label == value)
            else {
                return None;
            };
            (
                "defaultProjectTrust",
                Value::String(trust.to_string()),
                NEXT_START,
            )
        }
        "double-escape-action" => ("doubleEscapeAction", Value::String(value.to_string()), ""),
        "tree-filter-mode" => ("treeFilterMode", Value::String(value.to_string()), ""),
        // Applied live by the render loop on its next tick (upstream
        // `switchTuiMode`); it waits while an extension overlay is open.
        "tui-mode" => {
            let mode = crate::theme_selection::TuiMode::parse(value).unwrap_or_default();
            options.screen.tui_mode = mode;
            ("tuiMode", Value::String(mode.as_str().to_string()), "")
        }
        // Read when the session ends, so it applies to this run's exit.
        "fullscreen-exit-output" => {
            let mode = FullscreenExitOutput::parse(value);
            options.exit_output = mode;
            (
                "fullscreenExitOutput",
                Value::String(mode.as_str().to_string()),
                " (applies to this session's exit)",
            )
        }
        "fullscreen-scrollbar" => {
            let mode = crate::theme_selection::ScrollbarMode::parse(value).unwrap_or_default();
            options.screen.scrollbar = mode;
            (
                "fullscreenScrollbar",
                Value::String(mode.as_str().to_string()),
                "",
            )
        }
        "fullscreen-copy-on-select" => {
            app.set_copy_on_select(flag);
            ("fullscreenCopyOnSelect", Value::Bool(flag), "")
        }
        "fullscreen-wheel-scroll-lines" => {
            let lines = value.parse::<u64>().ok().map(|lines| lines.clamp(1, 100));
            options.screen.wheel_scroll_lines = lines.map(|lines| lines as usize);
            let json = match lines {
                Some(lines) => Value::from(lines),
                None => Value::String("auto".to_string()),
            };
            ("fullscreenWheelScrollLines", json, "")
        }
        // Upstream `onThemeChange`: persist the setting and apply it (a
        // `light/dark` pair resolves against the terminal's appearance).
        "theme" => {
            if let Err(err) = app.set_theme_setting(value) {
                app.info(format!("/settings: {err}"));
                return None;
            }
            ("theme", Value::String(value.to_string()), "")
        }
        other => {
            app.info(format!("/settings: unknown setting {other:?}"));
            return None;
        }
    };
    let applied = format!("{} → {value}", settings_label(id));
    save(app, sources, key, json, &applied, note);
    effect
}

/// The transcript name of a row (its upstream label, lower-cased).
fn settings_label(id: &str) -> String {
    match id {
        "autocompact" => "auto-compact".to_string(),
        "fullscreen-copy-on-select" => "copy on select".to_string(),
        other => other.replace('-', " "),
    }
}

// ============================================================================
// Submenus
// ============================================================================

fn open_submenu(
    app: &mut App,
    options: &mut InteractiveOptions,
    sources: &ConfigSources,
    id: &str,
) {
    let state = &mut options.pickers.settings_panel;
    match id {
        "theme" => {
            let snapshot = config::load_settings(sources);
            let current = current_theme_setting(app, &snapshot);
            let available = crate::theme_selection::available_theme_names();
            let preferred = |name: Option<&str>| -> String {
                match name {
                    Some(name) if available.iter().any(|theme| theme == name) => name.to_string(),
                    _ if available.iter().any(|theme| theme == SYSTEM_THEME_NAME) => {
                        SYSTEM_THEME_NAME.to_string()
                    }
                    _ => available
                        .first()
                        .cloned()
                        .unwrap_or_else(|| SYSTEM_THEME_NAME.to_string()),
                }
            };
            let auto = parse_auto_theme_setting(Some(&current));
            let fixed = (auto.is_none() && !current.contains('/')).then_some(current.as_str());
            let terminal_light = pi_tui::theme::terminal_theme() == TerminalTheme::Light;
            let (light, dark) = match &auto {
                Some((light, dark)) => (light.clone(), dark.clone()),
                None => {
                    let name = preferred(fixed);
                    (name.clone(), name)
                }
            };
            let single = match (&auto, fixed) {
                (_, Some(fixed)) => preferred(Some(fixed)),
                (Some((light, dark)), None) => {
                    preferred(Some(if terminal_light { light } else { dark }))
                }
                (None, None) => preferred(None),
            };
            state.theme = ThemeMenu {
                original: current,
                automatic: auto.is_some(),
                single,
                light,
                dark,
                terminal_light,
                available,
            };
            if state.theme.automatic {
                state.active = Active::ThemeAutomatic;
                show_automatic_menu(app, &state.theme);
            } else {
                state.active = Active::ThemeSingle;
                show_single_menu(app, &state.theme);
            }
        }
        "warnings" => {
            state.active = Active::Warnings;
            let snapshot = config::load_settings(sources);
            let enabled = Reader {
                snapshot: &snapshot,
            }
            .bool("warnings.anthropicExtraUsage", true);
            let list = SettingsList::new(
                vec![
                    SettingItem::new("anthropic-extra-usage", "Anthropic extra usage")
                        .with_description(
                            "Warn when Anthropic subscription auth may use paid extra usage",
                        )
                        .with_values(["true", "false"], boolean(enabled)),
                ],
                1,
            );
            open(app, SettingsSubmenu::list("", &[], list));
        }
        "model-thinking" => {
            state.active = Active::ModelStep;
            show_model_step(app, options, sources);
        }
        other => app.info(format!("/settings: '{other}' has no submenu")),
    }
}

fn open(app: &mut App, submenu: SettingsSubmenu) {
    if let Some(list) = app.settings_mut() {
        list.open_submenu(submenu);
    }
}

fn close(app: &mut App, row: &str, value: Option<String>) {
    if let Some(list) = app.settings_mut() {
        list.close_submenu();
        if let Some(value) = value {
            list.set_value(row, value);
        }
    }
}

fn theme_items(available: &[String], current: &str) -> Vec<SubmenuItem> {
    available
        .iter()
        .map(|name| {
            let marker = if name == current { "✓ " } else { "  " };
            let item = SubmenuItem::new(name.clone(), format!("{marker}{name}"));
            if name == SYSTEM_THEME_NAME {
                item.with_description("Theme created from your terminal's colors")
            } else {
                item
            }
        })
        .collect()
}

fn show_single_menu(app: &mut App, theme: &ThemeMenu) {
    let mut items = theme_items(&theme.available, &theme.single);
    let system = items
        .iter()
        .position(|item| item.value == SYSTEM_THEME_NAME)
        .map(|index| items.remove(index));
    let mut ordered: Vec<SubmenuItem> = system.into_iter().collect();
    ordered.push(
        SubmenuItem::new(AUTOMATIC_THEME_VALUE, "  automatic")
            .with_description("Use separate themes for light and dark terminal appearance"),
    );
    ordered.extend(items);
    open(
        app,
        SettingsSubmenu::Select(SelectSubmenu::new(
            "Theme",
            "Select a theme, or choose automatic to follow terminal appearance.",
            ordered,
            &theme.single,
        )),
    );
}

fn show_automatic_menu(app: &mut App, theme: &ThemeMenu) {
    let mut light = SettingItem::new("light-theme", "Light theme")
        .with_description("Theme to use in automatic mode when the terminal is light");
    light.current_value = theme.light.clone();
    let mut dark = SettingItem::new("dark-theme", "Dark theme")
        .with_description("Theme to use in automatic mode when the terminal is dark");
    dark.current_value = theme.dark.clone();
    let items = vec![
        light,
        dark,
        SettingItem::new("apply", "Apply")
            .with_description("Save and go back")
            .with_values(["save and go back"], "save and go back"),
        SettingItem::new("single-mode", "Change mode")
            .with_description("Switch to one theme for light and dark")
            .with_values(["switch to single theme"], "switch to single theme"),
    ];
    let list = SettingsList::new(items, 4);
    open(
        app,
        SettingsSubmenu::list(
            "Automatic Theme",
            &[
                "Choose themes for terminal light and dark appearance.",
                "Light/dark detection requires terminal support.",
            ],
            list,
        ),
    );
}

fn preview(app: &mut App, setting: &str) {
    // Upstream `themeController.preview`: a failure keeps the current theme.
    let _ = app.set_theme_setting(setting);
}

fn model_key(provider: &str, id: &str) -> String {
    format!("{provider}/{id}")
}

fn show_model_step(app: &mut App, options: &InteractiveOptions, sources: &ConfigSources) {
    let snapshot = config::load_settings(sources);
    let overrides = model_thinking_overrides(&snapshot);
    let mut models = sorted_models_available(&options.models, options.credential_store.as_ref());
    let current_key = options
        .pickers
        .settings_panel
        .current_model
        .as_ref()
        .map(|(provider, id)| model_key(provider, id))
        .or_else(|| {
            options
                .model
                .as_ref()
                .map(|model| model_key(&model.provider.0, &model.id))
        });
    let default_key = config::load_default_model(sources).map(|(p, m)| model_key(&p, &m));
    let rank = |key: &str| -> u8 {
        if Some(key) == current_key.as_deref() {
            0
        } else if Some(key) == default_key.as_deref() {
            1
        } else {
            2
        }
    };
    models.sort_by(|a, b| {
        let a_key = model_key(&a.0.to_string(), &a.1.id);
        let b_key = model_key(&b.0.to_string(), &b.1.id);
        rank(&a_key)
            .cmp(&rank(&b_key))
            .then_with(|| a.0.to_string().cmp(&b.0.to_string()))
    });
    let mut items: Vec<SubmenuItem> = models
        .iter()
        .map(|(provider, model)| {
            let key = model_key(&provider.to_string(), &model.id);
            let item = SubmenuItem::new(key.clone(), format!("{} [{provider}]", model.id));
            match overrides.get(&key) {
                Some(level) => item.with_description(level.clone()),
                None => item,
            }
        })
        .collect();
    if items.is_empty() {
        items.push(
            SubmenuItem::new(NO_MODELS_VALUE, "No models available")
                .with_description("Log in to a provider or configure an API key first"),
        );
    }
    let preselect = current_key.or(default_key).unwrap_or_default();
    open(
        app,
        SettingsSubmenu::Select(
            SelectSubmenu::new(
                "Per-Model Thinking Level",
                "Select a model to configure",
                items,
                &preselect,
            )
            .searchable(true)
            .with_layout(12, 46)
            .with_step(0, 2),
        ),
    );
}

fn show_level_step(
    app: &mut App,
    options: &InteractiveOptions,
    sources: &ConfigSources,
    key: &str,
) -> bool {
    let models = sorted_models_available(&options.models, options.credential_store.as_ref());
    let Some((provider, model)) = models
        .iter()
        .find(|(provider, model)| model_key(&provider.to_string(), &model.id) == key)
    else {
        return false;
    };
    let snapshot = config::load_settings(sources);
    let overrides = model_thinking_overrides(&snapshot);
    let active = overrides.get(key).cloned();
    let supports = crate::thinking::model_supports_thinking(model);
    let mut items: Vec<SubmenuItem> = crate::thinking::available_thinking_levels(supports)
        .iter()
        .map(|level| {
            let name = level.as_str();
            let marker = if active.as_deref() == Some(name) {
                "✓ "
            } else {
                "  "
            };
            SubmenuItem::new(name, format!("{marker}{name}"))
                .with_description(crate::thinking::level_description(*level))
        })
        .collect();
    if active.is_some() {
        items.push(
            SubmenuItem::new(CLEAR_OVERRIDE_VALUE, "  (clear override)").with_description(format!(
                "Revert to global default ({})",
                config::load_default_thinking_level(sources).as_str()
            )),
        );
    }
    open(
        app,
        SettingsSubmenu::Select(
            SelectSubmenu::new(
                format!("Thinking Level for {} [{provider}]", model.id),
                "Select default thinking level for this model",
                items,
                active.as_deref().unwrap_or_default(),
            )
            .with_step(1, 2),
        ),
    );
    true
}

/// Persist a per-model override (upstream `setModelThinkingLevel` /
/// `removeModelThinkingLevel`). The whole object is written because model
/// ids may contain `.`, which a dotted settings path would split.
fn save_model_thinking(
    app: &mut App,
    sources: &ConfigSources,
    key: &str,
    level: Option<ThinkingLevel>,
) {
    let snapshot = config::load_settings(sources);
    let mut entries: Map<String, Value> = snapshot
        .global()
        .get("modelThinkingLevels")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    match level {
        Some(level) => {
            entries.insert(key.to_string(), Value::String(level.as_str().to_string()));
        }
        None => {
            entries.remove(key);
        }
    }
    let applied = match level {
        Some(level) => format!("thinking level for {key} → {}", level.as_str()),
        None => format!("thinking level override for {key} cleared"),
    };
    if entries.is_empty() {
        match config::remove_user_setting(sources, "modelThinkingLevels") {
            Ok(path) => app.info(format!(
                "/settings: {applied} (saved to {})",
                path.display()
            )),
            Err(err) => app.info(format!(
                "/settings: {applied}, but saving to settings.json failed: {err}"
            )),
        }
    } else {
        save(
            app,
            sources,
            "modelThinkingLevels",
            Value::Object(entries),
            &applied,
            "",
        );
    }
}

fn handle_submenu_event(
    app: &mut App,
    options: &mut InteractiveOptions,
    sources: &ConfigSources,
    event: SubmenuEvent,
    effects: &mut Vec<AgentEffect>,
) {
    let active = options.pickers.settings_panel.active.clone();
    match (active, event) {
        // ---- theme: single mode -------------------------------------------
        (Active::ThemeSingle, SubmenuEvent::Preview(value)) => {
            let theme = &options.pickers.settings_panel.theme;
            let setting = if value == AUTOMATIC_THEME_VALUE {
                theme.automatic_setting()
            } else {
                value
            };
            preview(app, &setting);
        }
        (Active::ThemeSingle, SubmenuEvent::Selected(value)) => {
            let state = &mut options.pickers.settings_panel;
            if value == AUTOMATIC_THEME_VALUE {
                state.theme.automatic = true;
                state.active = Active::ThemeAutomatic;
                let setting = state.theme.setting();
                let theme = state.theme.clone();
                preview(app, &setting);
                show_automatic_menu(app, &theme);
            } else {
                state.theme.single = value.clone();
                state.active = Active::None;
                close(app, "theme", Some(value.clone()));
                effects.extend(apply_setting_change(app, options, sources, "theme", &value));
            }
        }
        (Active::ThemeSingle | Active::ThemeAutomatic, SubmenuEvent::Cancelled) => {
            let state = &mut options.pickers.settings_panel;
            state.active = Active::None;
            let original = state.theme.original.clone();
            preview(app, &original);
            close(app, "theme", None);
        }
        // ---- theme: automatic mode ----------------------------------------
        (Active::ThemeAutomatic, SubmenuEvent::ListActivated(id)) => {
            let state = &mut options.pickers.settings_panel;
            let light = id == "light-theme";
            if !light && id != "dark-theme" {
                return;
            }
            state.active = Active::ThemePick { light };
            let current = if light {
                state.theme.light.clone()
            } else {
                state.theme.dark.clone()
            };
            let (title, description) = if light {
                (
                    "Light Theme",
                    "Select the theme to use for light terminal appearance",
                )
            } else {
                (
                    "Dark Theme",
                    "Select the theme to use for dark terminal appearance",
                )
            };
            let items = theme_items(&state.theme.available, &current);
            open(
                app,
                SettingsSubmenu::Select(SelectSubmenu::new(title, description, items, &current)),
            );
        }
        (Active::ThemeAutomatic, SubmenuEvent::ListChanged { id, .. }) => {
            let state = &mut options.pickers.settings_panel;
            match id.as_str() {
                "single-mode" => {
                    state.theme.automatic = false;
                    state.theme.single = state.theme.active_automatic();
                    state.active = Active::ThemeSingle;
                    let theme = state.theme.clone();
                    preview(app, &theme.single);
                    show_single_menu(app, &theme);
                }
                "apply" => {
                    let setting = state.theme.automatic_setting();
                    state.active = Active::None;
                    close(app, "theme", Some(setting.clone()));
                    effects.extend(apply_setting_change(
                        app, options, sources, "theme", &setting,
                    ));
                }
                _ => {}
            }
        }
        (Active::ThemePick { .. }, SubmenuEvent::Preview(value)) => preview(app, &value),
        (Active::ThemePick { light }, SubmenuEvent::Selected(value)) => {
            let state = &mut options.pickers.settings_panel;
            if light {
                state.theme.light = value;
            } else {
                state.theme.dark = value;
            }
            state.active = Active::ThemeAutomatic;
            let theme = state.theme.clone();
            preview(app, &theme.setting());
            show_automatic_menu(app, &theme);
        }
        (Active::ThemePick { .. }, SubmenuEvent::Cancelled) => {
            let state = &mut options.pickers.settings_panel;
            state.active = Active::ThemeAutomatic;
            let theme = state.theme.clone();
            preview(app, &theme.setting());
            show_automatic_menu(app, &theme);
        }
        // ---- warnings -------------------------------------------------------
        (Active::Warnings, SubmenuEvent::ListChanged { id, value }) => {
            if id == "anthropic-extra-usage" {
                save(
                    app,
                    sources,
                    "warnings.anthropicExtraUsage",
                    Value::Bool(value == "true"),
                    &format!("Anthropic extra usage warning → {value}"),
                    NO_EFFECT,
                );
            }
        }
        (Active::Warnings, SubmenuEvent::Cancelled) => {
            options.pickers.settings_panel.active = Active::None;
            close(app, "warnings", None);
        }
        // ---- per-model thinking (two steps, loops) --------------------------
        (Active::ModelStep, SubmenuEvent::Selected(key)) => {
            if key == NO_MODELS_VALUE {
                return;
            }
            if show_level_step(app, options, sources, &key) {
                options.pickers.settings_panel.active = Active::LevelStep { model: key };
            }
        }
        (Active::ModelStep, SubmenuEvent::Cancelled) => {
            options.pickers.settings_panel.active = Active::None;
            let snapshot = config::load_settings(sources);
            let summary = overrides_summary(model_thinking_overrides(&snapshot).len());
            close(app, "model-thinking", Some(summary));
        }
        (Active::LevelStep { model }, SubmenuEvent::Selected(level)) => {
            let Some((provider, id)) = model.split_once('/') else {
                return;
            };
            let level = if level == CLEAR_OVERRIDE_VALUE {
                None
            } else {
                match crate::thinking::parse_thinking_level(&level) {
                    Some(level) => Some(level),
                    None => return,
                }
            };
            save_model_thinking(app, sources, &model, level);
            effects.push(AgentEffect::ModelThinking {
                provider: provider.to_string(),
                model: id.to_string(),
                level,
            });
            // Upstream `loop: true`: back to the model step.
            options.pickers.settings_panel.active = Active::ModelStep;
            show_model_step(app, options, sources);
        }
        (Active::LevelStep { .. }, SubmenuEvent::Cancelled) => {
            options.pickers.settings_panel.active = Active::ModelStep;
            show_model_step(app, options, sources);
        }
        // A submenu the state machine no longer tracks: close it rather than
        // leave the user in a menu nothing answers.
        (Active::None, SubmenuEvent::Cancelled | SubmenuEvent::Selected(_)) => {
            if let Some(list) = app.settings_mut() {
                list.close_submenu();
            }
        }
        _ => {}
    }
}
