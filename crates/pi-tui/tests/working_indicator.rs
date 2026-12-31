//! `ctx.ui.setWorkingIndicator(options?)` — the frame table and cadence
//! behind the busy indicator.
//!
//! Upstream hands the options straight to the active status indicator
//! (`interactive-mode.ts:2164-2170`); `WorkingIndicatorOptions` is
//! `{frames?: string[], intervalMs?: number}` (`types.ts:117-123`) and
//! `frames: []` is the documented way to switch the indicator off.
//!
//! The Rust port keeps the same knob on the shared [`Spinner`] state and
//! mirrors it onto the two places the indicator paints: the footer's busy
//! segment and (markdown off) the transcript's streaming header row. These
//! tests drive the real transport — `apply_reserved_status`, the same call
//! the extension bridge makes — so a regression here breaks the extension
//! API, not just a component.

use std::sync::Arc;

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId};
use pi_tui::app::{App, AppConfig};
use pi_tui::components::loader::{SPINNER_FRAMES, SPINNER_INTERVAL_MS};

const WIDTH: u16 = 60;
const HEIGHT: u16 = 12;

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

fn app() -> App {
    let agent = Agent::new(AgentOptions::new(
        faux_model(),
        Arc::new(FauxProvider::default()),
        "you are pi",
    ));
    App::new(
        &agent,
        AppConfig {
            session_id: "working-indicator".into(),
            ..AppConfig::default()
        },
    )
}

/// Markdown off, so the streaming header row (the transcript face of the
/// indicator) is painted at all — the default config renders assistant
/// items as markdown and that path has no working row.
fn app_plain() -> App {
    let mut app = app();
    app.set_markdown(false);
    app
}

/// An App with one in-flight assistant stream, so the working header row
/// ("<glyph> Working…") is on screen.
fn streaming_app() -> App {
    let mut app = app_plain();
    app.messages_mut()
        .push(pi_tui::message::MessageItem::assistant_streaming());
    app
}

/// The whole snapshot as trimmed text rows.
///
/// The live render loop mirrors the spinner's current frame onto the
/// message view once per frame ([`App::render_to_buffer`]); the snapshot
/// path skips that beat, so the test does the same mirror by hand — the
/// glyph the header paints is then whatever the spinner's table holds
/// right now.
fn rows(app: &mut App) -> Vec<String> {
    let frame = app.spinner().frame();
    app.messages_mut().set_spinner_frame(frame);
    app.render_snapshot(WIDTH, HEIGHT)
        .lines
        .iter()
        .map(|line| line.trim().to_string())
        .collect()
}

/// The glyph row the indicator paints, or `None` when there is none.
fn indicator_row(app: &mut App, glyph: char) -> Option<String> {
    rows(app).into_iter().find(|row| row.starts_with(glyph))
}

#[test]
fn a_frame_table_replaces_the_glyph_the_busy_row_paints() {
    let mut app = streaming_app();
    let default = SPINNER_FRAMES[0];
    assert!(
        indicator_row(&mut app, default).is_some(),
        "the streaming header paints the default glyph before any extension configures it"
    );

    assert!(app.apply_reserved_status("__working_indicator", Some(r##"{"frames":["#","*"]}"##),));
    let row = indicator_row(&mut app, '#').expect("the custom glyph paints");
    assert!(
        indicator_row(&mut app, default).is_none(),
        "the default glyph is gone, replaced by {row:?}"
    );

    // Restore: `None` text is upstream's call with no argument.
    assert!(app.apply_reserved_status("__working_indicator", None));
    assert!(
        indicator_row(&mut app, default).is_some(),
        "restoring defaults brings the built-in table back"
    );
    assert_eq!(app.spinner().interval_ms(), SPINNER_INTERVAL_MS);
}

#[test]
fn an_interval_only_payload_keeps_the_frames_and_changes_the_cadence() {
    let mut app = streaming_app();
    assert!(app.apply_reserved_status("__working_indicator", Some(r#"{"intervalMs":250}"#)));
    assert_eq!(app.spinner().interval_ms(), 250);
    assert!(
        indicator_row(&mut app, SPINNER_FRAMES[0]).is_some(),
        "an interval without frames keeps the built-in table"
    );
}

#[test]
fn an_empty_frame_table_switches_the_indicator_off() {
    let mut app = streaming_app();
    assert!(app.apply_reserved_status("__working_indicator", Some(r#"{"frames":[]}"#)));
    assert!(app.spinner().is_hidden());
    let painted = rows(&mut app)
        .into_iter()
        .find(|row| SPINNER_FRAMES.iter().any(|glyph| row.starts_with(*glyph)));
    assert_eq!(
        painted, None,
        "`frames: []` is upstream's documented off switch; no glyph row may remain"
    );

    // And back on again.
    assert!(app.apply_reserved_status("__working_indicator", Some(r#"{"frames":["+"]}"#)));
    assert!(indicator_row(&mut app, '+').is_some());
}

#[test]
fn a_malformed_payload_leaves_the_spinner_alone() {
    let mut app = streaming_app();
    assert!(app.apply_reserved_status("__working_indicator", Some("not json")));
    assert_eq!(app.spinner().interval_ms(), SPINNER_INTERVAL_MS);
    assert!(indicator_row(&mut app, SPINNER_FRAMES[0]).is_some());

    // A payload with neither documented key must not clear anything either.
    assert!(app.apply_reserved_status("__working_indicator", Some(r#"{"unknown":1}"#)));
    assert!(indicator_row(&mut app, SPINNER_FRAMES[0]).is_some());
}

/// The reserved key is swallowed whether or not it is known — a transport
/// key must never leak into the footer's extension-status row as text.
#[test]
fn the_reserved_key_never_reaches_the_status_row() {
    let mut app = streaming_app();
    assert!(app.apply_reserved_status("__working_indicator", Some(r##"{"frames":["#"]}"##),));
    let painted = rows(&mut app).join("\n");
    assert!(
        !painted.contains("__working_indicator"),
        "the bridge's key is transport, not text: {painted}"
    );
    assert!(
        !painted.contains("frames"),
        "the payload is not shown either: {painted}"
    );
}
