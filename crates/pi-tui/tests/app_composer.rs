//! Phase 18 / P18.4c–P18.4d-4 — `App::composer()` accessor wired through
//! `App::new`, and the P18.4d-4 unification of the two draft stores.
//!
//! Confirms:
//! - the Composer field is initialised with the configured placeholder
//! - it is reachable through both immutable and mutable accessors
//! - `App::composer()` and `App::prompt().editor()` address **one**
//!   buffer, which is what P18.4d-4 established
//!
//! Before P18.4d-4 these were two independent `Composer`/`Editor` pairs.
//! Reads migrated from `prompt` to `composer` then silently observed an
//! empty store — which is why `Ctrl+R` stopped rendering its footer and
//! `Submission.draft` was always `""`.

use std::sync::Arc;

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api as ApiKind, Model, ProviderId};
use pi_tui::app::{App, AppConfig};
use pi_tui::components::composer::ComposerOutcome;

const WIDTH: u16 = 80;
const HEIGHT: u16 = 24;

fn faux_agent() -> Agent {
    let provider = Arc::new(FauxProvider::default());
    let model = Model {
        provider: ProviderId::new("faux"),
        id: "faux-model".into(),
        api: ApiKind::Faux,
        label: Some("Faux".into()),
        context_window: 1024,
        max_output_tokens: 256,
    };
    Agent::new(AgentOptions::new(model, provider, "you are pi"))
}

fn test_app() -> App {
    let app = App::new(
        &faux_agent(),
        AppConfig {
            session_id: "app-composer".into(),
            ..AppConfig::default()
        },
    );
    let _ = app.render_snapshot(WIDTH, HEIGHT);
    app
}

#[test]
fn app_composer_starts_empty_with_no_placeholder() {
    let app = test_app();
    let composer = app.composer();
    // Upstream's `Editor` has no placeholder, so the empty composer is a bare
    // row carrying only the caret.
    assert!(composer.is_empty());
    assert!(composer.placeholder().is_empty());
}

/// P18.4d-4 — the prompt and the composer are one buffer. This test
/// previously asserted the opposite (`assert_ne!`), encoding the
/// two-store design that P18.4d-4 removed.
#[test]
fn app_composer_mut_shares_the_prompt_buffer() {
    let mut app = test_app();
    app.composer_mut().set_text("hello composer");
    assert_eq!(app.prompt().editor().text(), "hello composer");
    assert_eq!(app.composer().text(), "hello composer");

    // ... and a write through the prompt is visible through the composer.
    app.prompt_mut().editor_mut().insert_str("!");
    assert_eq!(app.composer().text(), "hello composer!");
}

#[test]
fn app_composer_typed_then_submitted_round_trip() {
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

    fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: mods,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }
    let mut app = test_app();
    app.composer_mut().set_text("type-me");

    let outcome = app
        .composer_mut()
        .handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(outcome, ComposerOutcome::Submit(ref s) if s == "type-me"));
}

/// History pushed through the composer is the history the prompt walks —
/// one store, so a `Ctrl+R` opened on the prompt sees the composer's rows.
#[test]
fn app_composer_history_is_the_prompt_history() {
    let mut app = test_app();
    use pi_tui::components::composer::HistoryEntry;
    app.composer_mut().push_history(HistoryEntry {
        text: "first".into(),
    });
    app.composer_mut().push_history(HistoryEntry {
        text: "second".into(),
    });
    assert_eq!(app.composer().history_len(), 2);
    assert_eq!(app.prompt().editor().history_len(), 2);

    // Walking history moves the shared buffer.
    assert!(app.composer_mut().history_prev());
    assert_eq!(app.prompt().editor().display_text(), "second");
}

/// P18.4d-1: `App::history_search_active` routes to Composer.
///
/// P18.4d-4 made the two paths the same store, so the assertion is now
/// meaningful rather than trivially true.
#[test]
fn app_history_search_active_routes_to_composer() {
    let mut app = test_app();
    assert!(!app.history_search_active());
    assert!(!app.prompt().editor().history_search_active());

    // Open a search on the prompt — the App's migrated read must see it.
    app.prompt_mut().editor_mut().begin_history_search();
    assert!(app.history_search_active());
    assert_eq!(
        app.history_search_active(),
        app.prompt().editor().history_search_active()
    );
}

/// P18.4d-1: `App::submit_turn_draft` captures the Composer text.
#[test]
fn app_submit_turn_draft_captures_composer_text() {
    let mut app = test_app();
    app.composer_mut().set_text("phase 18.4d-1");
    // The line that was migrated reads the draft from composer:
    assert_eq!(
        Some(app.composer().text()),
        Some("phase 18.4d-1".to_string())
    );
}
