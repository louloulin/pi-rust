//! `--use-theme`, `--no-themes` and `--tui-mode` resolution.
//!
//! All three flags used to be parsed by `cli.rs` and then dropped on the
//! floor: nothing read them, so `pi --use-theme light` silently rendered
//! with the default palette and `pi --tui-mode regular` looked like it
//! worked. Upstream implements all three
//! (`packages/coding-agent/src/cli/args.ts:180-216`,
//! `main.ts:662`/`770`/`943`), so this module is where the port now
//! applies them. `--tui-mode` (with the `tuiMode` setting and the other
//! screen settings) resolves to a [`ScreenSettings`] the interactive driver
//! reads.

use std::path::{Path, PathBuf};

use pi_tui::theme::{
    available_themes_in, default_custom_themes_dir, resolve_theme_in, set_theme_search_paths,
    theme_search_paths, ColorMode, ThemeSearchPaths,
};

use crate::config::{self, ConfigSources};

/// The TUI presentation mode `--tui-mode` / `tuiMode` selects:
/// `Regular` (main screen, transcript in the terminal's scrollback) or
/// `Fullscreen` (alternate screen; upstream's default, v1.3.0
/// `settings-defaults.ts`: `tuiMode: "fullscreen"`).
pub use pi_tui::terminal::ScreenMode as TuiMode;
pub use pi_tui::ScrollbarMode;

/// A resolved `--use-theme <name>` selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeSelection {
    /// The theme name, verbatim from the command line.
    pub name: String,
    /// Directory searched for `<name>.json`, or `None` when custom theme
    /// discovery is off (`--no-themes`).
    pub custom_dir: Option<PathBuf>,
}

/// The upstream `--tui-mode` values.
pub const TUI_MODES: [&str; 2] = ["regular", "fullscreen"];

/// Validate `--tui-mode`, defaulting to upstream's `fullscreen` when the
/// flag is absent. See [`parse_tui_mode_flag`] for the variant that keeps
/// "absent" distinct (so the `tuiMode` setting can decide).
///
/// The error text matches upstream's argument-parser wording
/// (`args.ts:208-215`) so a user migrating a command line sees the same
/// shape they would get from the TS build.
pub fn resolve_tui_mode(raw: Option<&str>) -> Result<TuiMode, String> {
    parse_tui_mode_flag(raw).map(Option::unwrap_or_default)
}

/// Validate `--tui-mode`: `None` when the flag was not given (upstream
/// `options.tuiMode ?? settingsManager.getTuiMode()`).
pub fn parse_tui_mode_flag(raw: Option<&str>) -> Result<Option<TuiMode>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    TuiMode::parse(raw).map(Some).ok_or_else(|| {
        format!(
            "Invalid TUI mode \"{raw}\". Valid values: {}",
            TUI_MODES.join(", ")
        )
    })
}

/// The screen settings the interactive driver applies: the TUI mode and
/// the renderer / transcript knobs upstream reads from `SettingsManager`.
///
/// Built once at startup ([`ScreenSettings::load_default`]) and updated in
/// place by `/settings`; the render loop applies whatever changed on its
/// next tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScreenSettings {
    /// `--tui-mode` › `tuiMode` › `fullscreen`.
    pub tui_mode: TuiMode,
    /// `terminal.clearOnShrink` › `PI_CLEAR_ON_SHRINK=1` › `false`
    /// (regular mode only, like upstream).
    pub clear_on_shrink: bool,
    /// `showHardwareCursor` › `PI_HARDWARE_CURSOR=1` › `false`.
    pub show_hardware_cursor: bool,
    /// `fullscreenScrollbar` (`auto` / `always` / `hidden`).
    pub scrollbar: ScrollbarMode,
    /// `fullscreenWheelScrollLines`; `None` is `auto`.
    pub wheel_scroll_lines: Option<usize>,
}

impl ScreenSettings {
    /// Resolve from a settings snapshot, the `--tui-mode` flag and the
    /// environment, with upstream's precedence (`settings-manager.ts`
    /// `getTuiMode` / `getClearOnShrink` / `getShowHardwareCursor` /
    /// `getFullscreenScrollbar` / `getFullscreenWheelScrollLines`).
    pub fn resolve(
        settings: &serde_json::Map<String, serde_json::Value>,
        flag: Option<TuiMode>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Self {
        use serde_json::Value;
        let env_on = |name: &str| env(name).as_deref() == Some("1");
        let tui_mode =
            flag.unwrap_or_else(|| match settings.get("tuiMode").and_then(Value::as_str) {
                Some("regular") => TuiMode::Regular,
                _ => TuiMode::Fullscreen,
            });
        let clear_on_shrink = settings
            .get("terminal")
            .and_then(Value::as_object)
            .and_then(|terminal| terminal.get("clearOnShrink"))
            .and_then(Value::as_bool)
            .unwrap_or_else(|| env_on("PI_CLEAR_ON_SHRINK"));
        let show_hardware_cursor = settings
            .get("showHardwareCursor")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| env_on("PI_HARDWARE_CURSOR"));
        let scrollbar = settings
            .get("fullscreenScrollbar")
            .and_then(Value::as_str)
            .and_then(ScrollbarMode::parse)
            .unwrap_or_default();
        let wheel_scroll_lines = settings
            .get("fullscreenWheelScrollLines")
            .and_then(Value::as_f64)
            .filter(|lines| lines.is_finite())
            .map(|lines| lines.floor().clamp(1.0, 100.0) as usize);
        Self {
            tui_mode,
            clear_on_shrink,
            show_hardware_cursor,
            scrollbar,
            wheel_scroll_lines,
        }
    }

    /// [`ScreenSettings::resolve`] against the process cwd's settings and
    /// the real environment.
    pub fn load_default(flag: Option<TuiMode>) -> Self {
        let snapshot = config::load_settings_default();
        Self::resolve(snapshot.merged(), flag, |name| std::env::var(name).ok())
    }
}

/// The theme sources for this run (upstream `ResourceLoader` theme
/// discovery): the custom themes directory, the `themes` setting (global
/// entries relative to the agent dir, project entries relative to
/// `<cwd>/.pi`), and the `--theme <path>` CLI entries (relative to `cwd`).
///
/// `--no-themes` drops discovery (the custom directory and the `themes`
/// setting) but keeps explicit `--theme` paths, the way upstream keeps
/// CLI-provided resources.
pub fn theme_sources(
    sources: &ConfigSources,
    cwd: &Path,
    cli_paths: &[String],
    no_themes: bool,
) -> ThemeSearchPaths {
    let mut paths = Vec::new();
    let mut custom_dir = None;
    if !no_themes {
        custom_dir = default_custom_themes_dir();
        let snapshot = config::load_settings(sources);
        let agent_dir = crate::paths::agent_dir_or_default();
        let project_base = cwd.join(crate::paths::CONFIG_DIR_NAME);
        let read = |layer: &serde_json::Map<String, serde_json::Value>| -> Vec<String> {
            match layer.get("themes") {
                Some(serde_json::Value::Array(entries)) => entries
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_string)
                    .collect(),
                _ => Vec::new(),
            }
        };
        for entry in read(snapshot.global()) {
            let expanded = crate::paths::expand_tilde(Path::new(&entry), &agent_dir);
            paths.push(crate::paths::resolve_against(&agent_dir, &expanded));
        }
        for entry in read(snapshot.project()) {
            let expanded = crate::paths::expand_tilde(Path::new(&entry), &project_base);
            paths.push(crate::paths::resolve_against(&project_base, &expanded));
        }
    }
    for entry in cli_paths {
        let expanded = crate::paths::expand_tilde(Path::new(entry), cwd);
        paths.push(crate::paths::resolve_against(cwd, &expanded));
    }
    ThemeSearchPaths { custom_dir, paths }
}

/// Install [`theme_sources`] for the process cwd as the process-wide theme
/// registry every theme lookup (`settings.json` `theme`, `/settings`,
/// `/reload`, `--use-theme`) resolves through.
pub fn install_theme_sources(cli_theme: Option<&str>, no_themes: bool) {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let sources = ConfigSources::discover(&cwd);
    let cli: Vec<String> = cli_theme.map(str::to_string).into_iter().collect();
    set_theme_search_paths(theme_sources(&sources, &cwd, &cli, no_themes));
}

/// Theme names offered by `/settings` (upstream `getAvailableThemes`):
/// `system` first, the rest sorted.
pub fn available_theme_names() -> Vec<String> {
    available_themes_in(&theme_search_paths())
}

/// Resolve `--use-theme <name>` together with `--no-themes`.
///
/// Returns `Ok(None)` when no theme was requested. Otherwise the name is
/// resolved against the built-ins and — unless `--no-themes` is set —
/// `~/.pi/agent/themes`, and an unresolvable name is an error rather than a
/// silent fallback: the user asked for a specific palette and would
/// otherwise spend the whole session wondering why it is not applied.
pub fn resolve_theme(
    use_theme: Option<&str>,
    no_themes: bool,
) -> Result<Option<ThemeSelection>, String> {
    let Some(name) = use_theme.map(str::trim).filter(|name| !name.is_empty()) else {
        return Ok(None);
    };
    if name.contains('/') || name.contains('\\') {
        // `load_theme` joins `<custom_dir>/<name>.json`, so a separator in
        // the name would let `--use-theme ../../etc/passwd` probe outside
        // the themes directory.
        return Err(format!(
            "Invalid theme name \"{name}\": expected a bare name"
        ));
    }
    let mut search = theme_search_paths();
    if no_themes {
        search.custom_dir = None;
    }
    let custom_dir = search.custom_dir.clone();
    // The probe uses the default colour mode: the mode only affects colour
    // quantisation, never *which* names resolve.
    if resolve_theme_in(name, ColorMode::default(), &search).is_err() {
        return Err(format!(
            "Unknown theme \"{name}\". Available themes: {}",
            available_themes_in(&search).join(", ")
        ));
    }
    Ok(Some(ThemeSelection {
        name: name.to_string(),
        custom_dir,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tui_mode_defaults_to_fullscreen() {
        assert_eq!(resolve_tui_mode(None).unwrap(), TuiMode::Fullscreen);
        assert_eq!(
            resolve_tui_mode(Some("fullscreen")).unwrap(),
            TuiMode::Fullscreen
        );
    }

    #[test]
    fn tui_mode_regular_is_accepted() {
        assert_eq!(resolve_tui_mode(Some("regular")).unwrap(), TuiMode::Regular);
        assert_eq!(parse_tui_mode_flag(None).unwrap(), None);
    }

    #[test]
    fn screen_settings_follow_upstream_precedence() {
        let settings: serde_json::Map<String, serde_json::Value> = serde_json::from_str(
            r#"{"tuiMode":"regular","fullscreenScrollbar":"hidden","fullscreenWheelScrollLines":500}"#,
        )
        .unwrap();
        let env = |name: &str| (name == "PI_CLEAR_ON_SHRINK").then(|| "1".to_string());
        let resolved = ScreenSettings::resolve(&settings, None, env);
        assert_eq!(resolved.tui_mode, TuiMode::Regular);
        assert!(
            resolved.clear_on_shrink,
            "env applies when the setting is unset"
        );
        assert!(!resolved.show_hardware_cursor);
        assert_eq!(resolved.scrollbar, ScrollbarMode::Hidden);
        assert_eq!(resolved.wheel_scroll_lines, Some(100));
        // The flag wins over the setting; the default is fullscreen.
        let flagged = ScreenSettings::resolve(&settings, Some(TuiMode::Fullscreen), |_| None);
        assert_eq!(flagged.tui_mode, TuiMode::Fullscreen);
        let empty = serde_json::Map::new();
        assert_eq!(
            ScreenSettings::resolve(&empty, None, |_| None).tui_mode,
            TuiMode::Fullscreen
        );
    }

    #[test]
    fn tui_mode_rejects_unknown_values_like_upstream() {
        let err = resolve_tui_mode(Some("fancy")).unwrap_err();
        assert_eq!(
            err,
            "Invalid TUI mode \"fancy\". Valid values: regular, fullscreen"
        );
    }

    #[test]
    fn no_theme_requested_resolves_to_none() {
        assert_eq!(resolve_theme(None, false).unwrap(), None);
        assert_eq!(resolve_theme(Some("  "), false).unwrap(), None);
    }

    #[test]
    fn a_builtin_theme_resolves() {
        let selection = resolve_theme(Some("light"), false).unwrap().unwrap();
        assert_eq!(selection.name, "light");
    }

    #[test]
    fn an_unknown_theme_is_an_error_not_a_silent_fallback() {
        let err = resolve_theme(Some("definitely-not-a-theme"), true).unwrap_err();
        assert!(
            err.starts_with("Unknown theme \"definitely-not-a-theme\""),
            "got: {err}"
        );
        assert!(err.contains("Available themes:"), "got: {err}");
    }

    #[test]
    fn no_themes_drops_the_custom_directory() {
        let selection = resolve_theme(Some("dark"), true).unwrap().unwrap();
        assert_eq!(selection.custom_dir, None);
    }

    #[test]
    fn a_theme_name_may_not_escape_the_themes_directory() {
        let err = resolve_theme(Some("../../etc/passwd"), false).unwrap_err();
        assert!(err.contains("expected a bare name"), "got: {err}");
    }
}
