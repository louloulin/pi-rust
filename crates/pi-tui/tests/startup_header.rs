//! The startup header's key hints, resolved against a live keybinding table.
//!
//! `pi-tui`'s own registry ships only the `tui.*` ids — the coding-agent
//! driver installs `app.*` (`APP_KEYBINDING_IDS`) before the App runs. These
//! tests install a table with the ids the header names, so the rows show real
//! chords, an override moves one, and an unbound action drops out.
//!
//! Kept in its own integration binary on purpose: `set_keybindings` mutates
//! process state, and cargo gives every `tests/*.rs` file its own process, so
//! this suite cannot race the header assertions in `busy_feedback.rs`.

use std::sync::{Arc, Mutex};

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId};
use pi_tui::app::{App, AppConfig, ExtensionHeader};
use pi_tui::component::TextComponent;
use pi_tui::keybindings::{
    reset_keybindings, set_keybindings, tui_default_keybindings, KeybindingDefinition,
    KeybindingsConfig, KeybindingsManager,
};

const WIDTH: u16 = 100;
const HEIGHT: u16 = 32;

/// A terminal too short for the expanded hint list — the 120×23 PTY capture
/// of LUM-1260 §3.
const SHORT_HEIGHT: u16 = 23;

/// The chords the header should resolve, one row per id it names.
const APP_CHORDS: &[(&str, &str)] = &[
    ("app.interrupt", "escape"),
    ("app.clear", "ctrl+c"),
    ("app.exit", "ctrl+d"),
    ("app.suspend", "ctrl+z"),
    ("app.thinking.cycle", "shift+tab"),
    ("app.model.cycleForward", "ctrl+p"),
    ("app.model.cycleBackward", "shift+ctrl+p"),
    ("app.model.select", "ctrl+l"),
    ("app.tools.expand", "ctrl+o"),
    ("app.thinking.toggle", "ctrl+t"),
    ("app.editor.external", "ctrl+e"),
    ("app.message.followUp", "alt+enter"),
    ("app.message.dequeue", "alt+up"),
    ("app.clipboard.pasteImage", "ctrl+v"),
];

/// `set_keybindings` is process-global, and cargo runs the tests in this
/// binary concurrently: every test that installs a table takes this lock.
static REGISTRY: Mutex<()> = Mutex::new(());

fn lock_registry() -> std::sync::MutexGuard<'static, ()> {
    REGISTRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Install the `tui.*` table plus `APP_CHORDS`, with `overrides` applied on
/// top (`(id, chord)` rows replace every chord of that id).
fn install(overrides: &[(&str, &str)]) {
    let mut definitions = tui_default_keybindings();
    let mut config = KeybindingsConfig::new();
    for (id, chord) in APP_CHORDS {
        definitions.push(((*id).to_string(), KeybindingDefinition::new([*chord])));
    }
    for (id, chord) in overrides {
        config.set(*id, [*chord]);
    }
    let mut manager = KeybindingsManager::new(definitions, KeybindingsConfig::new());
    manager.set_user_bindings(config);
    set_keybindings(manager);
}

fn faux_model() -> Model {
    Model {
        provider: ProviderId::new("faux"),
        id: "faux-model".into(),
        api: Api::Faux,
        label: Some("Faux".into()),
        context_window: 1024,
        max_output_tokens: 256,
    }
}

/// The header rows for the expanded shape — the full `STARTUP_HINTS` list.
fn header_lines() -> Vec<String> {
    expanded_header_lines(ExtensionHeader::Hidden)
}

/// The header rows for the compact shape — the default, upstream
/// `getStartupExpansionState()` (`interactive-mode.ts:1298-1300`).
fn compact_header_lines() -> Vec<String> {
    let agent = Agent::new(AgentOptions::new(
        faux_model(),
        Arc::new(FauxProvider::default()),
        "you are pi",
    ));
    let app = App::new(
        &agent,
        AppConfig {
            session_id: "startup-header".into(),
            startup_header: true,
            startup_header_expanded: false,
            ..AppConfig::default()
        },
    );
    // Batch 1.5: row 0 is the top full-width `─` rule — the header content
    // starts at row 1.
    skip_top_rule(app.render_snapshot(WIDTH, HEIGHT).lines)
}

/// The expanded header for one [`AppConfig`], with the startup header forced on.
fn header_lines_with(extension_header: ExtensionHeader) -> Vec<String> {
    expanded_header_lines(extension_header)
}

/// The expanded header, which is what every hint-row assertion below reads:
/// `startup_header_expanded` is `false` in [`AppConfig::default`], so the
/// tests have to ask for the list explicitly.
fn expanded_header_lines(extension_header: ExtensionHeader) -> Vec<String> {
    let agent = Agent::new(AgentOptions::new(
        faux_model(),
        Arc::new(FauxProvider::default()),
        "you are pi",
    ));
    let app = App::new(
        &agent,
        AppConfig {
            session_id: "startup-header".into(),
            startup_header: true,
            startup_header_expanded: true,
            extension_header,
            ..AppConfig::default()
        },
    );
    // Batch 1.5: row 0 is the top full-width `─` rule — the header content
    // starts at row 1.
    skip_top_rule(app.render_snapshot(WIDTH, HEIGHT).lines)
}

/// Drop the top `─` rule row that [`App::render_to_buffer_impl`] paints
/// before everything else. Callers get only the chrome rows they were
/// reading before Batch 1.5 added the rule.
fn skip_top_rule(mut lines: Vec<String>) -> Vec<String> {
    if !lines.is_empty() && lines[0].chars().all(|c| c == '─') {
        lines.remove(0);
    }
    lines
}

#[test]
fn the_header_resolves_the_live_chords() {
    let _guard = lock_registry();
    install(&[]);
    let text = header_lines().join("\n");

    // One row per `STARTUP_HINTS` entry that is bound, in table order, with
    // the effective chord — the same text `/hotkeys` prints.
    assert!(text.contains("Esc to interrupt"), "{text}");
    assert!(text.contains("Ctrl+C to clear"), "{text}");
    assert!(text.contains("Ctrl+C twice to exit"), "{text}");
    assert!(text.contains("Ctrl+D to exit (empty)"), "{text}");
    // LUM-1308 gave both of these a consumer, so the header advertises them
    // (they were filtered out while the chords were false ads — LUM-1240).
    assert!(text.contains("Ctrl+Z to suspend"), "{text}");
    assert!(text.contains("Ctrl+E for external editor"), "{text}");
    // LUM-1319: the reverse history search is a real composer chord, so the
    // header advertises it. `historySearchNext` ships unbound, so the pair
    // collapses to the one bound chord (Ctrl+S is upstream's).
    assert!(text.contains("Ctrl+R to search history"), "{text}");
    assert!(text.contains("Shift+Tab to cycle thinking level"), "{text}");
    assert!(
        text.contains("Ctrl+P/Shift+Ctrl+P to cycle models"),
        "{text}"
    );
    assert!(text.contains("Ctrl+L to select model"), "{text}");
    assert!(text.contains("Ctrl+O to expand tools"), "{text}");
    assert!(text.contains("Ctrl+T to expand thinking"), "{text}");
    assert!(text.contains("/ for commands"), "{text}");
    assert!(text.contains("! to run bash"), "{text}");
    assert!(text.contains("!! to run bash (no context)"), "{text}");
    assert!(text.contains("Alt+Enter to queue follow-up"), "{text}");
    assert!(
        text.contains("Alt+Up to edit all queued messages"),
        "{text}"
    );
    assert!(
        text.contains("Ctrl+V to paste image (with text fallback)"),
        "{text}"
    );
    assert!(text.contains("drop files to attach"), "{text}");

    reset_keybindings();
}

#[test]
fn an_override_moves_the_chord_on_the_header() {
    let _guard = lock_registry();
    install(&[("app.tools.expand", "ctrl+y")]);
    let text = header_lines().join("\n");

    assert!(text.contains("Ctrl+Y to expand tools"), "{text}");
    // The released default is gone with it — on both the expanded row and the
    // compact row, since they name the same chord (see
    // `the_compact_header_names_the_chord_that_opens_the_list`).
    let compact = compact_header_lines().join("\n");
    assert!(!text.contains("Ctrl+O"), "{text}");
    assert!(!compact.contains("Ctrl+O"), "{compact}");

    reset_keybindings();
}

/// Upstream's compact shape, `logo + compactInstructions + compactOnboarding +
/// blank + onboarding` (`interactive-mode.ts:953`). It is the default:
/// `getStartupExpansionState()` is `verbose || toolOutputExpanded`
/// (`:1298-1300`), and neither is set on a plain launch.
#[test]
fn the_default_header_is_upstreams_compact_block() {
    let _guard = lock_registry();
    install(&[]);
    // Nothing is set on top of `AppConfig::default`, so this is exactly what a
    // plain `pi` launch renders.
    let lines = compact_header_lines();

    assert!(lines[0].starts_with("pi v"), "logo first: {lines:?}");
    // compactInstructions: one `key description` row, the five pairs joined by
    // a muted separator — no indent, unlike the expanded list's rows.
    assert_eq!(
        lines[1], "Esc interrupt · Ctrl+C/Ctrl+D clear/exit · / commands · ! bash · Ctrl+O more",
        "{lines:?}"
    );
    // compactOnboarding, naming the very chord that opens the list.
    assert_eq!(
        lines[2], "Press Ctrl+O to show full startup help and loaded resources.",
        "{lines:?}"
    );
    assert_eq!(
        lines[3], "",
        "blank row before the onboarding line: {lines:?}"
    );
    assert!(
        lines[4].starts_with("Pi can explain its own features"),
        "onboarding line closes the block: {lines:?}"
    );

    reset_keybindings();
}

/// The compact row is filtered exactly like the expanded one, so a chord the
/// expanded list drops cannot survive here as a false ad.
#[test]
fn the_compact_header_drops_an_unbound_pair() {
    let _guard = lock_registry();
    // `app.interrupt` is unbound in this table.
    let mut definitions = tui_default_keybindings();
    for (id, chord) in APP_CHORDS {
        if *id == "app.interrupt" {
            continue;
        }
        definitions.push(((*id).to_string(), KeybindingDefinition::new([*chord])));
    }
    set_keybindings(KeybindingsManager::new(
        definitions,
        KeybindingsConfig::new(),
    ));
    let lines = compact_header_lines();
    assert_eq!(
        lines[1], "Ctrl+C/Ctrl+D clear/exit · / commands · ! bash · Ctrl+O more",
        "{lines:?}"
    );

    reset_keybindings();
}

#[test]
fn an_unbound_action_is_dropped_from_the_header() {
    let _guard = lock_registry();
    // `app.clear` drives two rows (clear / exit); unregistering it removes
    // both rather than printing a blank key column.
    let mut definitions = tui_default_keybindings();
    for (id, chord) in APP_CHORDS {
        if *id == "app.clear" {
            continue;
        }
        definitions.push(((*id).to_string(), KeybindingDefinition::new([*chord])));
    }
    set_keybindings(KeybindingsManager::new(
        definitions,
        KeybindingsConfig::new(),
    ));
    let text = header_lines().join("\n");

    assert!(!text.contains("to clear"), "{text}");
    assert!(!text.contains("twice to exit"), "{text}");
    // Its neighbours are untouched.
    assert!(text.contains("Esc to interrupt"), "{text}");
    assert!(text.contains("Ctrl+D to exit (empty)"), "{text}");

    reset_keybindings();
}

#[test]
fn the_header_keeps_the_live_component_rows() {
    let _guard = lock_registry();
    install(&[]);
    let text = header_lines().join("\n");

    // The `is_wired` filter only governs the `app.*` namespace. The `tui.*`
    // rows are consumed by the `pi-tui` components themselves, so gating them
    // on a hand-kept list would delete live shortcuts — the first cut of the
    // filter did exactly that and silently dropped this row, which only the
    // real PTY capture caught (LUM-1242). Pin it from now on.
    assert!(
        text.contains("Ctrl+K to delete to end"),
        "the live `tui.editor.deleteToLineEnd` row disappeared:\n{text}"
    );
    assert!(
        text.contains("Ctrl+C to clear"),
        "the live `app.clear` row disappeared:\n{text}"
    );

    reset_keybindings();
}

// --- Stage 71 (LUM-1239): the extension summary row ---------------------

#[test]
fn the_header_lists_the_loaded_extensions() {
    let lines = header_lines_with(ExtensionHeader::Loaded {
        count: 2,
        names: vec![
            "./fixture-ext.mjs".into(),
            "~/.pi/agent/extensions/foo.mjs".into(),
        ],
    });

    // Directly under the title row, so `pi -e ./ext.mjs` is discoverable
    // without scrolling.
    assert!(lines[0].starts_with("pi v"), "{:?}", lines[0]);
    assert_eq!(
        lines[1],
        "2 extension(s): ./fixture-ext.mjs, ~/.pi/agent/extensions/foo.mjs"
    );
}

#[test]
fn the_header_says_extensions_none_when_they_are_disabled() {
    let text = header_lines_with(ExtensionHeader::Disabled).join("\n");
    assert!(
        text.contains("extensions: none (--no-extensions)"),
        "{text}"
    );
}

#[test]
fn a_run_without_extensions_has_no_extension_row() {
    // Default config = `ExtensionHeader::Hidden`: the pre-Stage-71 header.
    let text = header_lines().join("\n");
    assert!(!text.contains("extension"), "{text}");
}

#[test]
fn a_loaded_row_with_no_names_is_hidden() {
    // Defensive: a count with an empty name list carries no information.
    let text = header_lines_with(ExtensionHeader::Loaded {
        count: 0,
        names: Vec::new(),
    })
    .join("\n");
    assert!(!text.contains("extension"), "{text}");
}

#[test]
fn an_extension_header_still_overrides_the_extension_summary() {
    // `ctx.ui.setHeader` replaces the whole built-in header
    // (`interactive-mode.ts:958`), including the new summary row.
    let agent = Agent::new(AgentOptions::new(
        faux_model(),
        Arc::new(FauxProvider::default()),
        "you are pi",
    ));
    let mut app = App::new(
        &agent,
        AppConfig {
            session_id: "startup-header".into(),
            startup_header: true,
            extension_header: ExtensionHeader::Loaded {
                count: 1,
                names: vec!["./fixture-ext.mjs".into()],
            },
            ..AppConfig::default()
        },
    );
    app.set_header(Some(Box::new(TextComponent::new(["-- custom header --"]))));
    let text = app.render_snapshot(WIDTH, HEIGHT).lines.join("\n");

    assert!(text.contains("-- custom header --"), "{text}");
    assert!(!text.contains("extension(s)"), "{text}");
}

/// The driver's table makes the expanded header ~21 rows tall. A 23-row
/// terminal cannot hold it *and* the composer *and* the status bar, so the
/// App folds the hint list for that frame rather than budget it all to the
/// header and clip the prompt off the bottom (LUM-1260 §3, LUM-1266).
#[test]
fn the_header_folds_on_a_terminal_that_cannot_hold_it() {
    let _guard = lock_registry();
    install(&[]);
    let agent = Agent::new(AgentOptions::new(
        faux_model(),
        Arc::new(FauxProvider::default()),
        "you are pi",
    ));
    let app = App::new(
        &agent,
        AppConfig {
            session_id: "startup-header".into(),
            startup_header: true,
            startup_header_expanded: true,
            ..AppConfig::default()
        },
    );
    let lines = app.render_snapshot(WIDTH, SHORT_HEIGHT).lines;
    let text = lines.join("\n");

    // The title and the way back to the hints survive; the hints themselves
    // do not (they cost 19 of the 23 rows).
    assert!(text.contains("pi v"), "{text}");
    assert!(
        text.contains("Press Ctrl+O to show full startup help"),
        "{text}"
    );
    assert!(!text.contains("to interrupt"), "folded:\n{text}");

    // The composer body is painted above its bottom rule and the status bar,
    // and the transcript keeps a real viewport instead of a single row.
    // Upstream's `Editor` has no placeholder, so the empty composer is a bare
    // row: ask the App where it is rather than scanning for text.
    let prompt_row = app.composer_area().1 as usize;
    // Batch 1.5: the top `─` rule occupies row 0, so the chrome budget is one
    // row shorter — the composer body sits two rows above the bottom rule, not
    // one.
    assert_eq!(prompt_row, SHORT_HEIGHT as usize - 3);
    assert!(
        !lines[SHORT_HEIGHT as usize - 1].trim().is_empty(),
        "the status bar is painted below the composer:\n{text}"
    );
    assert!(
        app.viewport().1 >= 3,
        "the transcript keeps at least the floor of rows: {:?}",
        app.viewport()
    );

    reset_keybindings();
}

/// LUM-1466: the fold threshold has to follow the status region's live
/// height, or a two-row footer (`pwd` row + stats row) leaves the header one
/// row too tall and `plan_chrome` silently drops the hint list's tail.
#[test]
fn a_two_row_footer_folds_the_header_one_row_earlier() {
    let _guard = lock_registry();
    install(&[]);

    // The smallest terminal that still keeps the expanded hint list.
    let hints_visible = |height: u16, cwd: Option<&str>| {
        let agent = Agent::new(AgentOptions::new(
            faux_model(),
            Arc::new(FauxProvider::default()),
            "you are pi",
        ));
        let mut app = App::new(
            &agent,
            AppConfig {
                session_id: "startup-header".into(),
                startup_header: true,
                startup_header_expanded: true,
                ..AppConfig::default()
            },
        );
        app.set_status_cwd(cwd.map(str::to_string));
        app.render_snapshot(WIDTH, height)
            .lines
            .join("\n")
            .contains("to interrupt")
    };

    let single_row = (6..40)
        .find(|height| hints_visible(*height, None))
        .expect("the hints fit somewhere with a one-row footer");
    let two_row = (6..40)
        .find(|height| hints_visible(*height, Some("/srv/repo")))
        .expect("the hints fit somewhere with a two-row footer");
    assert_eq!(
        two_row,
        single_row + 1,
        "the location row costs the header exactly one row"
    );

    reset_keybindings();
}
