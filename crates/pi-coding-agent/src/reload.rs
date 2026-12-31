//! `/reload` — re-read the on-disk configuration the *running* TUI consumes.
//!
//! Upstream `handleReloadCommand`
//! (`packages/coding-agent/src/modes/interactive/interactive-mode.ts:5972`)
//! rebuilds the session, keybindings, extensions, skills, prompts, themes and
//! context files in place. This port re-reads the two slices the running
//! [`App`] actually owns:
//!
//! | slice | source | effect |
//! |---|---|---|
//! | keybindings | `<agent dir>/keybindings.json` | the merged table is re-resolved and re-installed into the process-wide `pi-tui` registry every component resolves chords against |
//! | UI settings | `settings.json` (`theme`, `fullscreenCopyOnSelect`, `hideThinkingBlock`, `autocompleteMaxVisible`, `quietStartup`) | live palette / copy-on-select / thinking visibility / dropdown height, plus `quietStartup` reported for the next start |
//!
//! Extensions are rebuilt by the caller, not here: `interactive::reload_extensions`
//! swaps the QuickJS host, the tool executor and the session handles, and it
//! runs first so a failure there is reported before these cheaper re-reads.
//! The **resource layer** (skills, prompts, context files) is re-read by
//! [`reload_resources`]; the driver installs the rebuilt system prompt on the
//! agent and the templates / skills in the composer's autocomplete.
//! [`ReloadReport`] carries exactly what was re-read and [`reload`] prints
//! that, so the transcript never claims more than this build performs.
//!
//! The wiring gap this closes is named in `interactive::run_interactive`:
//! "the render loop has no reload trigger yet", while
//! [`reload_keybindings`](crate::keybindings::reload_keybindings) already
//! existed as the pair of calls the reload has to make.

use std::path::{Path, PathBuf};

use pi_tui::app::App;

use crate::config::{self, ConfigSources};
use crate::keybindings::{reload_keybindings, KeybindingsManager};

/// What [`reload`] re-read, and what it deliberately left alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReloadReport {
    /// The `keybindings.json` the manager resolves against. Always set:
    /// the config layer always knows the agent-dir path it *would* read,
    /// whether or not the file exists.
    pub keybindings_path: PathBuf,
    /// Whether that file exists — an absent file keeps the defaults.
    pub keybindings_file_exists: bool,
    /// Override **entries** read from the file, in declaration order.
    /// Entries naming no known keybinding id are counted here and dropped
    /// by the manager's rebuild, exactly as at startup.
    pub binding_overrides: usize,
    /// Theme applied from `settings.json`, when that file names one.
    pub theme: Option<String>,
    /// Theme named by `settings.json` that could not be resolved, with the
    /// resolver's message.
    pub theme_error: Option<String>,
    /// Copy-on-select applied from `settings.json`.
    pub copy_on_select: bool,
    /// `hideThinkingBlock` applied from `settings.json` (LUM-1310).
    pub hide_thinking_block: bool,
    /// `autocompleteMaxVisible` after the editor's 3..=20 clamp (LUM-1310).
    pub autocomplete_max_visible: usize,
    /// `quietStartup` as written to disk. Reported but **not** applied: the
    /// startup header is a layout decision, and a `--no-header` CLI flag has
    /// to keep winning over the setting (LUM-1310).
    pub quiet_startup: bool,
}

/// Re-read `keybindings.json` and `settings.json` and apply them to the live
/// [`App`], printing one honest summary line (plus a scope note) into the
/// transcript.
///
/// `agent_dir` is the directory holding `keybindings.json`
/// ([`crate::paths::agent_dir_or_default`] in the TUI path — passed in so
/// tests can point at a temp dir); `sources` is the settings pair
/// (`interactive::settings_sources`).
pub fn reload(app: &mut App, agent_dir: &Path, sources: &ConfigSources) -> ReloadReport {
    // Keybindings: rebuild the merged table from the same agent dir the
    // startup path used, then re-install it. `reload_keybindings` is the
    // pair (`reload()` + `install`) that comment points at: the registry
    // holds a *clone* of the table, so re-reading the file without
    // re-installing would be invisible to the components.
    let mut manager = KeybindingsManager::create(agent_dir);
    let keybindings_path = manager
        .config_path()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| agent_dir.join(crate::keybindings::KEYBINDINGS_FILE_NAME));
    let keybindings_file_exists = keybindings_path.exists();
    reload_keybindings(&mut manager);

    // UI settings: the keys `/settings` writes and the running App consumes.
    // All are applied unconditionally — a file that omits a key means "the
    // default", which is exactly what a reload should land on.
    //
    // LUM-1310 adds `hideThinkingBlock` and `autocompleteMaxVisible`, both of
    // which upstream re-applies live (as `/settings` does,
    // `interactive-mode.ts:4674,4738`). `quietStartup` is re-read and
    // reported but deliberately not applied — see [`ReloadReport`].
    let ui = config::load_ui_settings(sources);
    let mut theme = None;
    let mut theme_error = None;
    // Re-read the theme sources (`themes` setting, custom directory) so a
    // theme added since startup resolves; `--theme` CLI paths stay.
    let mut search = pi_tui::theme::theme_search_paths();
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let fresh =
        crate::theme_selection::theme_sources(sources, &cwd, &[], search.custom_dir.is_none());
    for path in fresh.paths {
        if !search.paths.contains(&path) {
            search.paths.push(path);
        }
    }
    pi_tui::theme::set_theme_search_paths(search);
    if let Some(setting) = ui.theme {
        match app.set_theme_setting(&setting) {
            Ok(_) => theme = Some(setting),
            Err(err) => theme_error = Some(err.to_string()),
        }
    }
    app.set_copy_on_select(ui.fullscreen_copy_on_select);
    app.set_thinking_visible(!ui.hide_thinking_block);
    app.set_autocomplete_max_visible(ui.autocomplete_max_visible);

    let report = ReloadReport {
        keybindings_path,
        keybindings_file_exists,
        binding_overrides: manager.get_user_bindings().len(),
        theme,
        theme_error,
        copy_on_select: ui.fullscreen_copy_on_select,
        hide_thinking_block: ui.hide_thinking_block,
        autocomplete_max_visible: app.autocomplete_max_visible(),
        quiet_startup: ui.quiet_startup,
    };
    for line in summary_lines(&report) {
        app.info(line);
    }
    report
}

/// The transcript lines `/reload` prints.
///
/// Split out from [`reload`] so the wording can be asserted without an App:
/// the first line states what changed, the second states what this build does
/// *not* re-read. Advertising a reload the port does not perform would be the
/// same class of defect as advertising a keybinding with no consumer.
pub fn summary_lines(report: &ReloadReport) -> Vec<String> {
    let bindings = if report.keybindings_file_exists {
        format!(
            "keybindings → {} override(s) from {}",
            report.binding_overrides,
            report.keybindings_path.display()
        )
    } else {
        format!(
            "keybindings → defaults ({} has no file)",
            report.keybindings_path.display()
        )
    };
    let theme = match (&report.theme, &report.theme_error) {
        (Some(name), _) => format!("theme → {name}"),
        (None, Some(err)) => format!("theme → not applied: {err}"),
        (None, None) => "theme → unchanged (settings.json names none)".to_string(),
    };
    let ui = format!(
        "thinking {}, autocomplete {} row(s), quiet startup {} (from the next start)",
        if report.hide_thinking_block {
            "hidden"
        } else {
            "shown"
        },
        report.autocomplete_max_visible,
        if report.quiet_startup { "on" } else { "off" },
    );
    // The resource layer (skills, prompts, context files) is re-read by
    // [`reload_resources`], which reports its own line.
    vec![format!("/reload: {bindings}; {theme}; {ui}")]
}

/// The resource layer `/reload` re-reads: the system prompt (skills, context
/// files, `SYSTEM.md` / `APPEND_SYSTEM.md`) and the prompt templates.
#[derive(Debug, Clone)]
pub struct ResourceReload {
    /// The rebuilt system prompt.
    pub system_prompt: String,
    /// The inputs it was built from (skills and context files included).
    pub system_prompt_options: crate::system_prompt::SystemPromptOptions,
    /// The reloaded prompt templates.
    pub prompt_templates: Vec<crate::prompt_templates::PromptTemplate>,
    /// Skill and prompt-template diagnostics, one line each.
    pub diagnostics: Vec<String>,
}

/// Re-read skills, prompt templates and context files from the same inputs
/// the launch used (upstream `session.reload()` → `resourceLoader.reload()`).
///
/// The launch flags (`--skill`, `--no-skills`, `--no-context-files`,
/// `--prompt-template`, `--system-prompt`, tool selection, …) are re-parsed
/// from the process arguments, so a reload honours them exactly as startup
/// did. `Err` when the arguments cannot be parsed (an embedder that did not
/// start from the `pi` command line), in which case nothing is changed.
pub fn reload_resources(
    extension_tools: &[pi_extensions::RegisteredToolPrompt],
    extension_resources: &pi_extensions::DiscoveredResources,
) -> Result<ResourceReload, String> {
    let cli = crate::cli::Cli::try_parse_with_aliases()
        .map_err(|_| "launch arguments unavailable; resources were not re-read".to_string())?;
    let (system_prompt, skill_diagnostics, system_prompt_options) =
        crate::resource_loader::build_cli_system_prompt_with_extensions(
            &cli,
            extension_tools,
            extension_resources,
        );
    let templates = crate::resource_loader::build_cli_prompt_templates_with_extensions(
        &cli,
        extension_resources,
    );
    let mut diagnostics: Vec<String> = skill_diagnostics
        .iter()
        .map(|d| match d.path.as_deref() {
            Some(path) => format!("skill {} ({})", d.message, path.display()),
            None => format!("skill {}", d.message),
        })
        .collect();
    diagnostics.extend(
        templates
            .diagnostics
            .iter()
            .map(|d| match d.path.as_deref() {
                Some(path) => format!("prompt template {} ({})", d.message, path.display()),
                None => format!("prompt template {}", d.message),
            }),
    );
    Ok(ResourceReload {
        system_prompt,
        system_prompt_options,
        prompt_templates: templates.templates,
        diagnostics,
    })
}

/// The transcript line for a finished [`reload_resources`].
pub fn resource_summary_line(reload: &ResourceReload) -> String {
    format!(
        "/reload: resources → {} skill(s), {} prompt template(s), {} context file(s)",
        reload.system_prompt_options.skills.len(),
        reload.prompt_templates.len(),
        reload.system_prompt_options.context_files.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> ReloadReport {
        ReloadReport {
            keybindings_path: PathBuf::from("/tmp/agent/keybindings.json"),
            keybindings_file_exists: true,
            binding_overrides: 2,
            theme: Some("light".into()),
            theme_error: None,
            copy_on_select: false,
            hide_thinking_block: false,
            autocomplete_max_visible: 5,
            quiet_startup: false,
        }
    }

    #[test]
    fn summary_names_the_file_and_the_override_count() {
        let lines = summary_lines(&report());
        assert!(lines[0].starts_with("/reload: "), "{}", lines[0]);
        assert!(lines[0].contains("2 override(s)"), "{}", lines[0]);
        assert!(
            lines[0].contains("/tmp/agent/keybindings.json"),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("theme → light"), "{}", lines[0]);
    }

    #[test]
    fn summary_says_so_when_there_is_no_keybindings_file() {
        let mut report = report();
        report.keybindings_file_exists = false;
        report.binding_overrides = 0;
        let lines = summary_lines(&report);
        assert!(lines[0].contains("defaults"), "{}", lines[0]);
        assert!(!lines[0].contains("override(s)"), "{}", lines[0]);
    }

    #[test]
    fn summary_reports_a_theme_that_failed_to_resolve() {
        let mut report = report();
        report.theme = None;
        report.theme_error = Some("no theme named \"neon\"".into());
        let lines = summary_lines(&report);
        assert!(lines[0].contains("not applied"), "{}", lines[0]);
        assert!(lines[0].contains("neon"), "{}", lines[0]);
    }

    #[test]
    fn summary_leaves_the_resource_layer_to_its_own_line() {
        // `reload_resources` reports skills / prompts / context files; this
        // summary covers keybindings, theme and the UI slice only.
        let lines = summary_lines(&report());
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(!lines[0].contains("not re-read"), "{lines:?}");
    }
}
