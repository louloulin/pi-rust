//! Chat-log scrollbar: geometry, hover highlight, drag and track clicks.
//!
//! Upstream keeps one `ScrollView` per pane and hit-tests the one under the
//! pointer (`packages/tui/src/tui-alt-screen.ts:1041-1109`). The App has a
//! single scrollable region — the message log — so the port collapses that
//! per-view model onto [`App::scrollbar_geometry`]; the module docs of
//! `pi_tui::app` spell out the deviations (no transient hide delay, bold
//! active styling, `render_snapshot` stays content-only).
//!
//! The palette values come from `assets/themes/dark.json`:
//! `scrollbarTrack` is `darkGray` and `scrollbarThumb` is `text`.

use std::sync::Arc;

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId};
use pi_tui::app::{App, AppConfig, ScrollbarGeometry, StepOutcome};
use pi_tui::input::{InputEvent, MouseButton, MouseGesture, MouseGestureKind};
use pi_tui::{Selector, SelectorItem};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

const WIDTH: u16 = 40;
/// Batch 1.5 spends row 0 on a full-width `─` rule line and shifts the whole
/// chrome down by one, so the message viewport starts at row 1 and is
/// `HEIGHT - 5` rows tall: the composer reserves its top rule, body row and
/// bottom rule plus the status bar, and the top rule eats the fifth row.
/// Hence `track_top = 1` and `track_height = 6`; the bottom-row coincidence
/// `thumb_top + thumb_height == track_top + track_height` at the tail still
/// holds (5 + 2 = 1 + 6 = 7).
const HEIGHT: u16 = 11;
/// Message viewport height, in rows. This is what the scrollbar's track
/// covers, so it is the value to derive the geometry from.
const VIEWPORT: u16 = HEIGHT - 5;
/// Rightmost column of the viewport = the scrollbar's column.
const BAR: u16 = WIDTH - 1;

/// Dark palette.
const TRACK: Color = Color::Rgb(72, 78, 82);
const THUMB: Color = Color::Rgb(151, 160, 165);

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
            session_id: "scrollbar".into(),
            ..AppConfig::default()
        },
    )
}

/// An App whose log holds `count` one-line items, rendered once so the
/// viewport is recorded.
fn app_with_lines(count: usize) -> App {
    let mut app = app();
    for i in 0..count {
        app.info(format!("line {i}"));
    }
    let _ = app.render_snapshot(WIDTH, HEIGHT);
    app
}

/// The interactive render path (with the scrollbar overlay).
fn render(app: &mut App) -> Buffer {
    let area = Rect {
        x: 0,
        y: 0,
        width: WIDTH,
        height: HEIGHT,
    };
    let mut buf = Buffer::empty(area);
    app.render_to_buffer(area, &mut buf);
    buf
}

fn style_at(buf: &Buffer, x: u16, y: u16) -> Style {
    buf.cell((x, y)).expect("cell in bounds").style()
}

fn symbol_at(buf: &Buffer, x: u16, y: u16) -> String {
    buf.cell((x, y))
        .expect("cell in bounds")
        .symbol()
        .to_string()
}

fn move_to(x: u16, y: u16) -> InputEvent {
    InputEvent::gesture(MouseGesture::new(MouseGestureKind::Move, x, y, false))
}

fn press(x: u16, y: u16) -> InputEvent {
    InputEvent::gesture(MouseGesture::new(
        MouseGestureKind::Press(MouseButton::Left),
        x,
        y,
        false,
    ))
}

fn drag(x: u16, y: u16) -> InputEvent {
    InputEvent::gesture(MouseGesture::new(
        MouseGestureKind::Drag(MouseButton::Left),
        x,
        y,
        false,
    ))
}

fn release(x: u16, y: u16) -> InputEvent {
    InputEvent::gesture(MouseGesture::new(
        MouseGestureKind::Release(MouseButton::Left),
        x,
        y,
        false,
    ))
}

fn geometry(app: &App) -> ScrollbarGeometry {
    app.scrollbar_geometry().expect("content overflows")
}

// ---------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------

#[test]
fn geometry_is_hidden_before_the_first_render_and_without_overflow() {
    let mut fresh = app();
    fresh.info("one line");
    assert_eq!(
        fresh.scrollbar_geometry(),
        None,
        "no viewport is recorded before the first render"
    );

    // Exactly one viewport of content still fits: the bar only exists when
    // there is something to scroll. Every item is boxed (upstream's
    // `Box(paddingX, 1, bgFn)` adds a pad row above and below the body), so
    // two items are exactly the 6-row viewport and a third overflows it.
    let fits = app_with_lines(2);
    assert_eq!(fits.scrollbar_geometry(), None);

    let overflows = app_with_lines(3);
    assert!(
        overflows.scrollbar_geometry().is_some(),
        "one line past the viewport shows the bar"
    );
}

#[test]
fn geometry_tracks_the_content_ratio_and_pins_the_thumb_to_the_bottom() {
    let mut app = app_with_lines(40);
    // 40 boxed items (pad, body, pad each) at width 40 fill 120 transcript
    // rows; the viewport is 6 rows, so max scroll is 120 - 6 = 114 and the
    // thumb keeps the 6/120 ratio, floored at the two-row minimum.
    let tail = geometry(&app);
    assert_eq!(tail.column, BAR);
    assert_eq!(tail.track_top, 1);
    assert_eq!(tail.track_height, VIEWPORT);
    assert_eq!(tail.max_scroll, 114);
    assert_eq!(tail.thumb_height, 2);
    assert_eq!(
        tail.thumb_top + tail.thumb_height,
        tail.track_top + tail.track_height,
        "a tail-pinned viewport puts the thumb flush with the track's end"
    );

    // Scrolling to the top puts the thumb at the track's start (row 1, with
    // the Batch 1.5 top rule above it).
    assert!(app.scroll_viewport_up(usize::MAX));
    assert_eq!(geometry(&app).thumb_top, 1);

    // Halfway up the log is halfway up the track: the 6-row track with a
    // 2-row thumb leaves four free rows, and 57 of the 114 scrollable rows
    // is exactly half of those, landing the thumb at row 1 + 2 = 3.
    assert!(app.scroll_viewport_down(57));
    let middle = geometry(&app);
    assert_eq!(
        middle.thumb_top, 3,
        "57/114 of the four free track-rows is two, plus track_top=1"
    );
    assert_eq!(middle.thumb_height, 2);

    // Back to the tail pins it again: 5 + 2 = 1 + 6 = track's exclusive end.
    assert!(app.scroll_viewport_to_bottom());
    let pinned = geometry(&app);
    assert_eq!(
        pinned.thumb_top + pinned.thumb_height,
        pinned.track_top + pinned.track_height,
    );
}

#[test]
fn the_bar_is_painted_only_by_the_interactive_path() {
    let mut app = app_with_lines(40);

    let buf = render(&mut app);
    // The Batch 1.5 top rule occupies row 0, so the scrollbar track starts
    // at row 1. The tail-pinned 2-row thumb covers rows 5 and 6.
    assert_eq!(
        symbol_at(&buf, BAR, 1),
        "│",
        "track rule in the last column"
    );
    assert_eq!(symbol_at(&buf, BAR, 5), "┃", "idle thumb glyph");
    assert_eq!(
        style_at(&buf, BAR, 1).fg,
        Some(TRACK),
        "track uses the scrollbarTrack slot"
    );
    assert_eq!(
        style_at(&buf, BAR, 5).fg,
        Some(THUMB),
        "thumb uses the scrollbarThumb slot"
    );
    assert!(
        !style_at(&buf, BAR, 5).add_modifier.contains(Modifier::BOLD),
        "an idle bar is not emphasised"
    );

    // The flat snapshot (and `/transcript`) stays content-only.
    let snapshot = app.render_snapshot(WIDTH, HEIGHT);
    assert!(
        snapshot.lines.iter().all(|line| !line.contains('│')),
        "render_snapshot omits the pointer affordance"
    );
}

#[test]
fn the_bar_is_absent_when_the_content_fits() {
    // Two boxed items are exactly the 6-row viewport, so nothing overflows.
    let mut app = app_with_lines(2);
    let buf = render(&mut app);
    for y in 0..HEIGHT {
        assert_ne!(
            symbol_at(&buf, BAR, y),
            "│",
            "row {y} must stay bare when nothing overflows"
        );
        assert_ne!(symbol_at(&buf, BAR, y), "┃");
    }
}

// ---------------------------------------------------------------------------
// Hover highlight
// ---------------------------------------------------------------------------

#[test]
fn hovering_the_bar_highlights_track_and_thumb() {
    let mut app = app_with_lines(40);
    assert!(!app.scrollbar_hovered());

    // A bare move over the thumb reveals the active rendering. The 2-row
    // tail thumb spans rows 5..=6 (track_top=1, track_height=6), so row 5 is
    // the thumb's top row.
    assert_eq!(app.step(move_to(BAR, 5)), StepOutcome::Redraw);
    assert!(app.scrollbar_hovered());
    let buf = render(&mut app);
    assert_eq!(symbol_at(&buf, BAR, 5), "█", "the active thumb is solid");
    assert!(
        style_at(&buf, BAR, 5).add_modifier.contains(Modifier::BOLD),
        "the active thumb is bold"
    );
    assert!(
        style_at(&buf, BAR, 1).add_modifier.contains(Modifier::BOLD),
        "the active track is bold too (Batch 1.5 shifted the track from row 0 to row 1)"
    );
    assert_eq!(style_at(&buf, BAR, 1).fg, Some(TRACK));

    // Leaving the bar clears the highlight.
    assert_eq!(app.step(move_to(5, 3)), StepOutcome::Redraw);
    assert!(!app.scrollbar_hovered());
    let buf = render(&mut app);
    assert_eq!(symbol_at(&buf, BAR, 5), "┃");
    assert!(!style_at(&buf, BAR, 5).add_modifier.contains(Modifier::BOLD));
}

#[test]
fn hover_needs_the_last_column_and_a_track_row() {
    let mut app = app_with_lines(40);
    // One column to the left of the bar.
    assert_eq!(app.step(move_to(BAR - 1, 3)), StepOutcome::Idle);
    assert!(!app.scrollbar_hovered());
    // Past the track (row `track_top + track_height` is the composer top
    // rule, one past the last track row).
    assert_eq!(app.step(move_to(BAR, VIEWPORT + 1)), StepOutcome::Idle);
    assert!(!app.scrollbar_hovered());
}

#[test]
fn a_modal_owns_the_bar_while_it_is_open() {
    let mut app = app_with_lines(40);
    app.open_selector(Selector::new(
        "models",
        vec![SelectorItem::new("model:faux", "faux")],
    ));
    assert_eq!(app.step(move_to(BAR, 3)), StepOutcome::Idle);
    assert!(!app.scrollbar_hovered());
    let _ = app.step(press(BAR, 3));
    assert!(
        !app.scrollbar_dragging(),
        "an overlay guards the scrollbar hit-test"
    );
}

// ---------------------------------------------------------------------------
// Clicks and drags
// ---------------------------------------------------------------------------

#[test]
fn pressing_the_track_jumps_to_the_pointer() {
    let mut app = app_with_lines(40);
    // The 6-row viewport pins the tail thumb at row 5 (track spans 1..7).
    assert_eq!(geometry(&app).thumb_top, 5, "starts at the tail");

    // Row 4 is on the track (the thumb spans 5..7). The press centres the
    // thumb on the pointer, i.e. jumps to the matching ratio.
    assert_eq!(app.step(press(BAR, 4)), StepOutcome::Redraw);
    assert!(app.scrollbar_dragging());
    assert_eq!(
        geometry(&app).thumb_top,
        3,
        "clicking halfway up the track scrolls halfway up the log"
    );
}

#[test]
fn pressing_the_thumb_does_not_jump_and_a_drag_reaches_both_extremes() {
    let mut app = app_with_lines(40);
    // The 6-row viewport pins the tail thumb at row 5 (track_top=1 +
    // max_thumb_top=4). Row 0 is the Batch 1.5 top rule, so the track
    // no longer reaches it.
    assert_eq!(geometry(&app).thumb_top, 5);

    // A press on the thumb starts the drag without moving the viewport.
    assert_eq!(app.step(press(BAR, 5)), StepOutcome::Idle);
    assert!(app.scrollbar_dragging());
    assert_eq!(geometry(&app).thumb_top, 5);

    // Dragging to the top of the track (row 1; row 0 is the rule) scrolls
    // to the top of the log.
    assert_eq!(app.step(drag(BAR, 1)), StepOutcome::Redraw);
    assert_eq!(geometry(&app).thumb_top, 1);
    assert_eq!(app.step(drag(BAR, 1)), StepOutcome::Idle, "no further move");

    // Dragging back to the bottom pins it to the track's end.
    assert_eq!(app.step(drag(BAR, VIEWPORT - 1)), StepOutcome::Redraw);
    let bottom = geometry(&app);
    assert_eq!(
        bottom.thumb_top + bottom.thumb_height,
        bottom.track_top + bottom.track_height,
    );

    // Midpoint: three of the four free track-rows up is roughly half the log.
    // Post-Batch 1.5 the track starts at row 1, so a pointer at row 4 parks
    // the thumb at row 4.
    assert_eq!(app.step(drag(BAR, 4)), StepOutcome::Redraw);
    assert_eq!(geometry(&app).thumb_top, 4);

    // The release ends the drag; a later move is not a scroll any more.
    assert_eq!(app.step(release(BAR, 4)), StepOutcome::Idle);
    assert!(!app.scrollbar_dragging());
    let frozen = geometry(&app).thumb_top;
    assert_eq!(app.step(drag(BAR, 1)), StepOutcome::Idle);
    assert_eq!(geometry(&app).thumb_top, frozen);
}

#[test]
fn a_pointer_drag_does_not_start_a_text_selection() {
    let mut app = app_with_lines(40);
    // The press lands on the bar, not in the text: no selection is armed and
    // the clipboard stays untouched.
    let _ = app.step(press(BAR, 5));
    assert!(!app.has_selection());
    assert_eq!(app.selection_text(), None);

    // A button-less move over the transcript must not steal the drag (it
    // would be a bare pointer move), and it must not clear the hover.
    assert_eq!(app.step(move_to(5, 3)), StepOutcome::Idle);
    assert!(app.scrollbar_dragging());
    assert!(app.scrollbar_hovered());
    assert!(!app.has_selection());

    // The drag keeps tracking the thumb after the pointer left the bar.
    // Row 0 is the Batch 1.5 top rule, so the top edge of the track is row 1;
    // dragging there parks the thumb at track_top=1.
    assert_eq!(app.step(drag(BAR, 1)), StepOutcome::Redraw);
    assert_eq!(geometry(&app).thumb_top, 1);
    let _ = app.step(release(BAR, 1));
    assert_eq!(app.take_clipboard_request(), None);
}
