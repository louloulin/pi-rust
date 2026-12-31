//! Selection granularity (word / line) and drag edge auto-scroll.
//!
//! Upstream's fullscreen TUI lets a double click select the word under the
//! pointer and a triple click the whole line (`SelectionGranularity`,
//! `packages/tui/src/tui-alt-screen.ts:104`), and keeps scrolling while a
//! drag rests on the viewport's top or bottom row
//! (`updateSelectionAutoScroll`, `tui-alt-screen.ts:1247-1297`). The App
//! reconstructs the click count from press timing because crossterm exposes
//! none, and advances the auto-scroll on the draw beat because this crate
//! has no timer thread — see the `app` module docs for both deviations.

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId};
use pi_tui::app::{App, AppConfig, StepOutcome};
use pi_tui::input::{InputEvent, MouseButton, MouseGesture, MouseGestureKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;

const WIDTH: u16 = 40;
/// Snapshot height. Batch 1.5 spends row 0 on a full-width `─` rule line, so
/// the message viewport starts at row 1 and is `HEIGHT - 5` rows tall: the
/// composer reserves its top rule, body row and bottom rule plus the status
/// bar, and the top rule eats the fifth row.
const HEIGHT: u16 = 11;
/// Message viewport height, in rows — the drag / click y-coordinates below
/// are all relative to a viewport anchored at row 1.
const VIEWPORT: usize = (HEIGHT - 5) as usize;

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

fn app_with_lines(lines: &[&str]) -> App {
    let agent = Agent::new(AgentOptions::new(
        faux_model(),
        std::sync::Arc::new(FauxProvider::default()),
        "you are pi",
    ));
    let mut app = App::new(
        &agent,
        AppConfig {
            session_id: "granularity".into(),
            ..AppConfig::default()
        },
    );
    for line in lines {
        app.info(line.to_string());
    }
    // Render once so `viewport` / `viewport_origin` describe a real screen.
    let _ = app.render_snapshot(WIDTH, HEIGHT);
    app
}

/// A log whose target line still lands inside one viewport of rows, so
/// `alpha beta-gamma delta` renders on row 5 (row 0 is the Batch 1.5 top
/// rule, rows 1..=6 are the viewport). Every line is an info block, and info
/// blocks are boxed (upstream's `Box(paddingX, 1, bgFn)`), so a one-line item
/// owns three transcript rows — pad, body, pad. Three blocks fill nine rows
/// and the tail-pinned 6-row viewport shows rows 3..=8, which puts
/// `alpha beta-gamma delta` on viewport row 5.
fn single_viewport_app() -> App {
    app_with_lines(&["filler a", "filler b", "alpha beta-gamma delta"])
}

/// A log long enough to scroll, showing its tail: the viewport spans rows
/// 1..=VIEWPORT and shows `[pad, line 38, pad, pad, line 39, pad]` (row 0 is
/// the Batch 1.5 top rule, and the 40 boxed items fill 120 transcript rows).
fn scrollable_app() -> App {
    let lines: Vec<String> = (0..40).map(|i| format!("line {i}")).collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    app_with_lines(&refs)
}

fn gesture(kind: MouseGestureKind, x: u16, y: u16) -> InputEvent {
    InputEvent::gesture(MouseGesture::new(kind, x, y, false))
}

fn press(x: u16, y: u16) -> InputEvent {
    gesture(MouseGestureKind::Press(MouseButton::Left), x, y)
}

fn drag(x: u16, y: u16) -> InputEvent {
    gesture(MouseGestureKind::Drag(MouseButton::Left), x, y)
}

fn release(x: u16, y: u16) -> InputEvent {
    gesture(MouseGestureKind::Release(MouseButton::Left), x, y)
}

fn reversed(buf: &Buffer, x: u16, y: u16) -> bool {
    buf.cell((x, y))
        .map(|cell| cell.modifier.contains(Modifier::REVERSED))
        .unwrap_or(false)
}

/// One full click: press + release on the same cell. Returns the outcome of
/// the press (the release is always `Idle` for an empty click).
fn click(app: &mut App, x: u16, y: u16) -> StepOutcome {
    let outcome = app.step(press(x, y));
    app.step(release(x, y));
    outcome
}

#[test]
fn double_click_selects_the_word_under_the_pointer() {
    let mut app = single_viewport_app();
    // Row 5 = "alpha beta-gamma delta" (row 0 is the Batch 1.5 top rule);
    // col 4 is inside "alpha".
    let _ = click(&mut app, 4, 5);
    assert_eq!(
        app.selection_text().as_deref(),
        None,
        "one click selects nothing"
    );
    let _ = click(&mut app, 4, 5);
    assert_eq!(app.selection_text().as_deref(), Some("alpha"));
}

#[test]
fn double_click_glues_tokens_across_a_joiner() {
    let mut app = single_viewport_app();
    // Col 10 is the `-` joiner between "beta" and "gamma".
    let _ = click(&mut app, 10, 5);
    let _ = click(&mut app, 10, 5);
    assert_eq!(app.selection_text().as_deref(), Some("beta-gamma"));
}

#[test]
fn triple_click_selects_the_whole_line() {
    let mut app = single_viewport_app();
    let _ = click(&mut app, 10, 5);
    let _ = click(&mut app, 10, 5);
    let _ = click(&mut app, 10, 5);
    assert_eq!(
        app.selection_text().as_deref(),
        Some("alpha beta-gamma delta")
    );
}

#[test]
fn the_click_count_cycles_back_to_character_after_three() {
    let mut app = single_viewport_app();
    let _ = click(&mut app, 10, 5);
    let _ = click(&mut app, 10, 5);
    let _ = click(&mut app, 10, 5);
    assert_eq!(
        app.selection_text().as_deref(),
        Some("alpha beta-gamma delta"),
        "third click is a line selection"
    );
    // The fourth click restarts the cycle at a single character.
    let _ = click(&mut app, 10, 5);
    assert_eq!(app.selection_text().as_deref(), None);
}

#[test]
fn a_second_click_on_another_word_is_a_fresh_character_selection() {
    let mut app = single_viewport_app();
    let _ = click(&mut app, 4, 5);
    // A different word column restarts the count, even within the interval.
    let _ = click(&mut app, 10, 5);
    assert_eq!(app.selection_text().as_deref(), None);
}

#[test]
fn a_slow_second_click_is_a_character_selection() {
    let mut app = single_viewport_app();
    let _ = click(&mut app, 10, 5);
    std::thread::sleep(std::time::Duration::from_millis(550));
    let _ = click(&mut app, 10, 5);
    assert!(
        !app.has_selection(),
        "a pause longer than 500 ms restarts the click count"
    );
}

#[test]
fn dragging_after_a_double_click_extends_by_whole_words() {
    let mut app = single_viewport_app();
    // First click, then the second press of the double click (still held).
    let _ = click(&mut app, 4, 5);
    assert_eq!(app.step(press(4, 5)), StepOutcome::Redraw);
    assert_eq!(app.selection_text().as_deref(), Some("alpha"));

    // Col 20 is inside "delta": the focus jumps by words, not characters.
    app.step(drag(20, 5));
    assert_eq!(
        app.selection_text().as_deref(),
        Some("alpha beta-gamma delta")
    );
}

#[test]
fn a_word_selection_is_rendered_in_reverse_video() {
    let mut app = single_viewport_app();
    let _ = click(&mut app, 10, 5);
    let _ = click(&mut app, 10, 5);

    let area = Rect::new(0, 0, WIDTH, HEIGHT);
    let mut buf = Buffer::empty(area);
    app.render_to_buffer(area, &mut buf);
    // "beta-gamma" occupies columns 6..16 on row 5 — the row's text begins at
    // column 0 now that the TS-parity pass dropped the `> ` label, and the
    // Batch 1.5 top rule shifted every content row down by one to make room
    // for itself.
    for x in 6..16 {
        assert!(reversed(&buf, x, 5), "column {x} is selected");
    }
    assert!(!reversed(&buf, 5, 5), "the space before is not selected");
    assert!(!reversed(&buf, 16, 5), "the space after is not selected");
}

#[test]
fn dragging_to_the_top_edge_autoscrolls_the_viewport() {
    let mut app = scrollable_app();
    // Row 2 carries line 38 (rows 1..=6 are `[pad, line 38, pad, pad, line
    // 39, pad]`, with row 0 the Batch 1.5 top rule).
    assert_eq!(
        app.step(press(0, 2)),
        StepOutcome::Redraw,
        "row 2 is line 38"
    );
    // Row 1 is the top edge (block 38's top pad row), so the drag arms the up
    // auto-scroll. Row 0 is the Batch 1.5 top rule and is outside the
    // viewport. Column 0 is the line's first glyph now that the `> ` label is
    // gone.
    assert_eq!(app.step(drag(0, 1)), StepOutcome::Redraw);
    // The anchor is the first glyph of `line 38` and the focus is the pad row
    // above it, so the selection is that row's newline plus the anchor cell.
    assert_eq!(
        app.selection_text().as_deref(),
        Some("\nl"),
        "the selection reaches the top visible line"
    );

    // Each beat moves the viewport one row up and carries the focus with it, so
    // the selection grows at the top by whatever the newly revealed row holds.
    // The rows are the boxed items' pad rows and bodies, so the text is
    // whatever window the scroll position lands on — assert that it keeps the
    // anchor and gains a row rather than pinning an exact string.
    let anchored = |app: &App| {
        let text = app.selection_text().unwrap_or_default();
        text.ends_with("\nl") && text.contains('\n')
    };
    assert!(app.advance_selection_autoscroll(), "first beat scrolls");
    assert!(anchored(&app), "the focus followed the viewport up");
    let first = app.selection_text().unwrap();
    assert!(app.advance_selection_autoscroll(), "second beat scrolls");
    let second = app.selection_text().unwrap();
    assert!(anchored(&app), "the focus followed the viewport up again");
    assert!(
        second.len() > first.len(),
        "the selection keeps growing upwards: {first:?} then {second:?}"
    );
    assert!(
        second.contains("line 37"),
        "the viewport actually scrolled up"
    );
}

#[test]
fn a_drag_away_from_the_edge_stops_the_autoscroll() {
    let mut app = scrollable_app();
    app.step(press(2, 4));
    app.step(drag(2, 0));
    assert!(app.advance_selection_autoscroll());

    // Moving the pointer back into the middle disarms the auto-scroll.
    app.step(drag(2, 2));
    assert!(
        !app.advance_selection_autoscroll(),
        "nothing is pending once the pointer leaves the edge"
    );
}

#[test]
fn autoscroll_stops_when_the_viewport_cannot_move() {
    // A log shorter than the viewport has no scrollback at all.
    let mut app = app_with_lines(&["only line"]);
    app.step(press(2, VIEWPORT as u16));
    app.step(drag(2, 0));
    assert!(
        !app.advance_selection_autoscroll(),
        "the viewport is already at the top"
    );
    assert!(!app.advance_selection_autoscroll());
}

#[test]
fn releasing_a_word_selection_copies_the_word() {
    let mut app = single_viewport_app();
    let _ = click(&mut app, 10, 5);
    app.step(press(10, 5));
    assert_eq!(app.selection_text().as_deref(), Some("beta-gamma"));
    // Copy-on-select fires on the release, like a character selection.
    app.step(release(10, 5));
    assert_eq!(app.take_clipboard_request().as_deref(), Some("beta-gamma"));
}
