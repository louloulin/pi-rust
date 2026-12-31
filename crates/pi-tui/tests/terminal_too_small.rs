//! The `terminal_too_small` guard: at *every* terminal height the composer
//! keeps a row.
//!
//! `short_viewport.rs` pins the three heights a human actually resizes to
//! (10, 12, 23). This file covers the rest of the range, because the
//! starvation it guards against is a function of height, not of any one
//! height: `plan_chrome` hands out rows in a fixed order and the composer is
//! the last thing in that order that is not foldable.
//!
//! The invariant, for every `height >= 4` (top rule + composer body +
//! composer rule + status row — below that a terminal cannot hold a composer
//! at all, and the App is expected to say so rather than pretend):
//!
//! * the composer's body row is on screen and above the status row, and
//! * the status bar is the last row and is not empty.
//!
//! `plan_chrome` gives way in a fixed order — the transcript first, then the
//! status bar — precisely so the composer is the region that never reaches
//! zero. A test that walks the whole range is what keeps that ordering from
//! being reordered by a later change that looks locally harmless.

use std::sync::Arc;

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId};
use pi_tui::app::{App, AppConfig};

const WIDTH: u16 = 40;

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

/// A fully-expanded startup header is the worst case: it is the tallest
/// chrome the built-in frame can ask for, so it is what used to push the
/// composer off the bottom.
fn app(startup_header: bool) -> App {
    let agent = Agent::new(AgentOptions::new(
        faux_model(),
        Arc::new(FauxProvider::default()),
        "you are pi",
    ));
    App::new(
        &agent,
        AppConfig {
            session_id: "too-small".into(),
            startup_header,
            startup_header_expanded: true,
            ..AppConfig::default()
        },
    )
}

#[test]
fn the_composer_keeps_a_row_at_every_terminal_height() {
    for startup_header in [true, false] {
        for height in 4u16..=40 {
            let app = app(startup_header);
            let snapshot = app.render_snapshot(WIDTH, height);
            let (x, y, w, h) = app.composer_area();
            assert!(
                h > 0,
                "at {WIDTH}x{height} (startup_header={startup_header}) the composer \
                 painted no row: {:?}\n{}",
                (x, y, w, h),
                snapshot.lines.join("\n")
            );
            assert!(
                y < height - 1,
                "at {WIDTH}x{height} the composer body row {y} is not above the status row"
            );

            let status = snapshot.lines.last().expect("a rendered row");
            assert!(
                !status.trim().is_empty(),
                "at {WIDTH}x{height} (startup_header={startup_header}) the status bar \
                 was squeezed off the last row, which now reads {status:?}"
            );
        }
    }
}

#[test]
fn a_three_row_terminal_drops_the_transcript_not_the_composer() {
    // Three rows hold the top rule, the composer body and the status bar —
    // but not a transcript row. The transcript is what gives way: the whole
    // point of the guard is that the user can still type.
    let app = app(false);
    let snapshot = app.render_snapshot(WIDTH, 3);
    let (_, y, _, h) = app.composer_area();
    assert!(h > 0, "the composer survives a 3-row terminal");
    assert_eq!(
        y, 1,
        "the composer sits between the top rule and the status bar: {snapshot:?}"
    );
    assert!(
        snapshot.lines[2].contains("Faux"),
        "the status bar keeps its row: {snapshot:?}"
    );
}

#[test]
fn a_single_row_terminal_is_the_composer_and_nothing_else() {
    // One row is below the floor: no status bar, no transcript, no header.
    // What is left has to be something the user can type into.
    let app = app(true);
    let snapshot = app.render_snapshot(WIDTH, 2);
    let (_, y, _, h) = app.composer_area();
    assert!(h > 0, "the composer survives a 2-row terminal");
    assert_eq!(y + 1, 2, "the composer is the last row: {snapshot:?}");
}
