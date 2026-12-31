//! The compact header upstream renders while the tools/header fold is on —
//! `logo + compactInstructions + compactOnboarding + blank + onboarding`
//! (`interactive-mode.ts:938-953`).
//!
//! Four things this file pins:
//!
//! * The `compactOnboarding` row uses the upstream wording:
//!   `Press <chord> to show full startup help and loaded resources.`
//! * That row is named after `app.tools.expand`, because that is the chord
//!   upstream folds the header with — there is no header-only binding.
//! * The same row also appears when the terminal is too short to hold the
//!   expanded hint list (LUM-1266 — the fold row uses the upstream string
//!   so both states point at the same chord).
//! * Both English and Chinese variants are wired through
//!   [`locale::header_folded_line`].

use std::sync::Arc;

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId};
use pi_tui::app::{App, AppConfig, StepOutcome};
use pi_tui::input::{Key, KeyCode, KeyModifiers};
use pi_tui::locale::{header_folded_line, Locale, HEADER_COMPACT_ONBOARDING_EN_TEMPLATE};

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

fn app_with(agent: &Agent, tweak: impl FnOnce(&mut AppConfig)) -> App {
    let mut config = AppConfig {
        session_id: "compact-onboarding".into(),
        ..AppConfig::default()
    };
    tweak(&mut config);
    App::new(agent, config)
}

fn ctrl_o() -> Key {
    Key::new(KeyCode::Char('o'), KeyModifiers::CONTROL)
}

#[test]
fn header_folded_line_uses_the_upstream_compact_onboarding_string() {
    // Upstream wording is the source of truth — the Rust port just plugs the
    // resolved chord into `{keys}`.
    let line = header_folded_line(Locale::En, "Ctrl+O");
    assert_eq!(
        line,
        "Press Ctrl+O to show full startup help and loaded resources."
    );
    assert_eq!(
        HEADER_COMPACT_ONBOARDING_EN_TEMPLATE,
        "Press {keys} to show full startup help and loaded resources."
    );
}

#[test]
fn header_folded_line_chinese_renders_a_translated_compact_onboarding_row() {
    let line = header_folded_line(Locale::Zh, "Ctrl+O");
    assert!(line.starts_with("按 Ctrl+O"), "{line}");
    assert!(line.contains("完整启动帮助"), "{line}");
}

#[test]
fn folding_the_header_swaps_the_hint_list_for_the_compact_block() {
    // The header starts in upstream's compact state (`getStartupExpansionState`
    // is `verbose || toolOutputExpanded`, `interactive-mode.ts:1298-1300`, and
    // neither is set here). `app.tools.expand` (`Ctrl+O`) is what opens the
    // full hint list — upstream folds the header on that same switch, because
    // the built-in header's `expanded` flag *is* `toolOutputExpanded`
    // (`interactive-mode.ts:4211-4219`) — so the swap goes both ways on the one
    // chord.
    let agent = Agent::new(AgentOptions::new(
        faux_model(),
        Arc::new(FauxProvider::default()),
        "you are pi",
    ));
    let mut app = app_with(&agent, |config| {
        config.startup_header = true;
    });
    let _ = app.render_snapshot(100, 32);

    assert!(!app.header_expanded(), "the header starts compact");

    let compact = app.render_snapshot(100, 32).lines;
    // Row 0 of the snapshot is the Batch 1.5 `─` rule; the title row now
    // sits at row 1, `compactInstructions` at row 2, and `compactOnboarding`
    // at row 3.
    assert!(compact[1].starts_with("pi v"), "title shows: {compact:?}");
    // Row 2 is `compactInstructions`, row 3 the `compactOnboarding` row right
    // under it, matching upstream's compact template. The instructions row is
    // never empty (the `/` and `!` pairs are literals, not bindings), so the
    // index is stable whatever table the process has installed.
    assert!(
        !compact[2].is_empty(),
        "compactInstructions row: {compact:?}"
    );
    assert_eq!(
        compact[3], "Press Ctrl+O to show full startup help and loaded resources.",
        "compactOnboarding row under the summary: {compact:?}"
    );
    assert!(
        !compact.join("\n").contains("to delete to end"),
        "the expanded hint list must not bleed into compact mode: {compact:?}"
    );

    // `Ctrl+O` brings the full hint list back.
    assert_eq!(app.step_key(ctrl_o()), StepOutcome::Redraw);
    assert!(app.header_expanded());
    let expanded = app.render_snapshot(100, 32).lines;
    assert!(
        expanded.join("\n").contains("to delete to end"),
        "the expanded hint list returns: {expanded:?}"
    );
    assert!(
        !expanded.join("\n").contains("to show full startup help"),
        "the compact rows are gone while expanded: {expanded:?}"
    );
}
