//! Chat-log text selection and copy-on-select in the fullscreen [`App`].
//!
//! The alternate screen hides the terminal's own scrollback *and* mouse
//! capture takes native text selection away, so upstream implements
//! selection itself and copies on release (`copyOnSelect ?? true`,
//! `packages/tui/src/tui-alt-screen.ts:272,1343-1379,1443-1462`). These
//! tests cover the component half: gesture handling, the selected text,
//! the reversed-video highlight and the clipboard request the driver
//! turns into an OSC 52 write.

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId};
use pi_tui::app::{App, AppConfig, StepOutcome};
use pi_tui::backend::event::{Event as CtEvent, KeyModifiers, MouseEvent, MouseEventKind};
use pi_tui::input::{InputEvent, MouseButton, MouseGesture, MouseGestureKind};
use pi_tui::selector::{Selector, SelectorItem};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;

const WIDTH: u16 = 40;
/// Snapshot height. Row 0 is the Batch-1.5 full-width `─` rule, and the
/// composer paints a `─` rule above *and* below its prompt row, with the
/// status bar last — so the message viewport starts at row 1 and is
/// `HEIGHT - 5` = 6 rows tall (rows 1..=6).
const HEIGHT: u16 = 11;
/// Rows the message viewport covers, starting at row 1.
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

fn app_with(config: AppConfig) -> App {
    let agent = Agent::new(AgentOptions::new(
        faux_model(),
        std::sync::Arc::new(FauxProvider::default()),
        "you are pi",
    ));
    App::new(&agent, config)
}

fn selection_app() -> App {
    selection_app_with(AppConfig {
        session_id: "selection".into(),
        ..AppConfig::default()
    })
}

fn selection_app_with(config: AppConfig) -> App {
    let mut app = app_with(config);
    for i in 0..40 {
        app.info(format!("line {i}"));
    }
    // Render once so `viewport` / `viewport_origin` describe a real screen.
    let _ = app.render_snapshot(WIDTH, HEIGHT);
    app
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

/// The rendered buffer for the App at its canonical test size.
fn buffer(app: &mut App) -> Buffer {
    let area = Rect::new(0, 0, WIDTH, HEIGHT);
    let mut buf = Buffer::empty(area);
    app.render_to_buffer(area, &mut buf);
    buf
}

fn reversed(buf: &Buffer, x: u16, y: u16) -> bool {
    buf.cell((x, y))
        .map(|cell| cell.modifier.contains(Modifier::REVERSED))
        .unwrap_or(false)
}

#[test]
fn drag_selects_characters_and_reports_the_text() {
    let mut app = selection_app();
    // Row 0 is the Batch-1.5 full-width top rule, so the viewport starts at
    // row 1 and is `HEIGHT - 5` = 6 rows tall (rows 1..=6). Every log item is
    // an info block, and info blocks are boxed (upstream's
    // `Box(paddingX, 1, bgFn)`), so a one-line item owns three transcript
    // rows: pad, body, pad. The 6-row viewport is therefore the tail
    // `[pad, line 38, pad, pad, line 39, pad]` and row 2 is `line 38`.
    // (Row 1 and row 6 are the viewport edges, where a drag arms the
    // autoscroll; row 2 selects plainly.)
    assert_eq!(
        app.step(press(0, 2)),
        StepOutcome::Redraw,
        "a press starts a selection"
    );
    assert_eq!(app.step(drag(6, 2)), StepOutcome::Redraw);
    // With the `> ` label gone (TS parity) the row is "line 38" from column 0,
    // so columns 0..=6 are the whole line.
    assert_eq!(app.selection_text().as_deref(), Some("line 38"));
}

#[test]
fn drag_across_lines_joins_them_with_newlines() {
    let mut app = selection_app();
    app.step(press(0, 2));
    app.step(drag(6, 3));
    assert_eq!(
        app.selection_text().as_deref(),
        // Rows 2 and 3 are `line 38` and the block's bottom pad row, so the
        // two rendered rows join with the separator the selection inserts.
        Some("line 38\n"),
        "each entry is the rendered row"
    );
}

#[test]
fn selection_survives_scrolling_and_follows_the_viewport() {
    let mut app = selection_app();
    app.step(press(0, 2));
    app.step(drag(6, 2));
    // Row 0 is the Batch-1.5 top rule; the 6-row viewport covers rows 1..=6
    // and shows `[pad, line 38, pad, pad, line 39, pad]`, so row 2 is line 38.
    assert_eq!(app.selection_text().as_deref(), Some("line 38"));

    // The selection is anchored to log lines, not screen rows: scrolling
    // keeps the text and carries the highlight along with the content.
    assert_eq!(
        app.step(InputEvent::wheel(true, false, 0, 0)),
        StepOutcome::Redraw
    );
    assert_eq!(app.selection_text().as_deref(), Some("line 38"));
    let buf = buffer(&mut app);
    assert!(
        !reversed(&buf, 2, 2),
        "one line further down means the second viewport row is a different line"
    );
    assert!(
        reversed(&buf, 2, 3),
        "the selected line is now the third viewport row"
    );

    // Scrolling the selection out of view drops the highlight without
    // touching the selection itself. A page is `viewport - 4` rows
    // (upstream `PAGE_SCROLL_OVERLAP`, `packages/tui/src/tui-alt-screen.ts:74`),
    // so on this 6-row snapshot one press is not enough and the loop says so
    // rather than hard-coding how many it takes.
    for press in 0..VIEWPORT {
        let outcome = app.step(InputEvent::key(
            pi_tui::input::KeyCode::PageUp,
            pi_tui::input::KeyModifiers::NONE,
        ));
        if press == 0 {
            assert_eq!(outcome, StepOutcome::Redraw);
        }
        let buf = buffer(&mut app);
        if !(1..=VIEWPORT as u16).any(|y| reversed(&buf, 2, y)) {
            break;
        }
    }
    assert_eq!(app.selection_text().as_deref(), Some("line 38"));
    let buf = buffer(&mut app);
    assert!(
        !(1..=VIEWPORT as u16).any(|y| reversed(&buf, 2, y)),
        "line 38 scrolled off the top"
    );
}

#[test]
fn selected_cells_are_rendered_in_reverse_video() {
    let mut app = selection_app();
    app.step(press(0, 2));
    app.step(drag(6, 2));

    let buf = buffer(&mut app);
    // The `> ` label is gone (TS parity), so the row's text starts at column 0
    // and the selected range covers columns 0..=6.
    for x in 0..=6 {
        assert!(reversed(&buf, x, 2), "column {x} is selected");
    }
    assert!(!reversed(&buf, 7, 2), "one past the focus is not selected");
}

#[test]
fn copy_on_select_queues_the_text_on_release() {
    let mut app = selection_app();
    // Row 1 is the first block's top pad row, so the drag targets row 2 —
    // `line 38`, the first content row the viewport shows.
    app.step(press(0, 2));
    app.step(drag(6, 2));
    assert_eq!(app.take_clipboard_request(), None, "not copied mid-drag");

    assert_eq!(app.step(release(6, 2)), StepOutcome::Idle);
    assert_eq!(app.take_clipboard_request().as_deref(), Some("line 38"));
    assert_eq!(
        app.take_clipboard_request(),
        None,
        "the request is consumed once"
    );
    // Upstream keeps the selection visible after copying.
    assert!(app.has_selection());
    assert_eq!(app.selection_text().as_deref(), Some("line 38"));
}

#[test]
fn copy_on_select_disabled_keeps_the_selection_without_copying() {
    let mut app = selection_app_with(AppConfig {
        session_id: "no-copy".into(),
        copy_on_select: false,
        ..AppConfig::default()
    });
    app.step(press(0, 2));
    app.step(drag(6, 2));
    app.step(release(6, 2));

    assert_eq!(app.take_clipboard_request(), None);
    assert_eq!(app.selection_text().as_deref(), Some("line 38"));
}

#[test]
fn a_click_clears_the_previous_selection() {
    let mut app = selection_app();
    app.step(press(2, 1));
    app.step(drag(8, 1));
    assert!(app.has_selection());

    // Press and release on the same cell leaves an empty selection, so a
    // plain click dismisses the old one.
    app.step(press(20, 4));
    assert_eq!(app.step(release(20, 4)), StepOutcome::Idle);
    assert!(!app.has_selection());
    assert_eq!(app.selection_text(), None);
    assert_eq!(app.take_clipboard_request(), None);
}

#[test]
fn gestures_outside_the_message_viewport_are_ignored() {
    let mut app = selection_app();
    // Row HEIGHT-1 is the status bar; the composer body row sits below the
    // transcript. Both are outside the message viewport, but a press on the
    // prompt would normally arm a composer drag — and a drag with an armed
    // prompt would still be the composer's, not a selection. Verify the
    // selection path stays Idle even though the prompt owns the gesture.
    let prompt_y = app.composer_area().1;
    assert_eq!(app.step(press(3, HEIGHT - 1)), StepOutcome::Idle);
    assert_eq!(app.step(drag(3, prompt_y)), StepOutcome::Idle);
    assert!(!app.has_selection());
}

#[test]
fn an_open_modal_swallows_gestures() {
    let mut app = selection_app();
    app.open_selector(Selector::new(
        "models",
        vec![SelectorItem::new("model:faux", "faux")],
    ));
    assert_eq!(app.step(press(2, 0)), StepOutcome::Idle);
    assert_eq!(app.step(drag(8, 0)), StepOutcome::Idle);
    assert!(!app.has_selection());
}

#[test]
fn non_left_buttons_do_not_start_a_selection() {
    let mut app = selection_app();
    for button in [MouseButton::Middle, MouseButton::Right] {
        assert_eq!(
            app.step(gesture(MouseGestureKind::Press(button), 2, 0)),
            StepOutcome::Idle,
            "{button:?}"
        );
    }
    assert!(!app.has_selection());
}

#[test]
fn a_drag_without_a_press_does_not_select() {
    let mut app = selection_app();
    assert_eq!(app.step(drag(8, 0)), StepOutcome::Idle);
    assert!(!app.has_selection());
}

#[test]
fn gestures_translate_from_crossterm_with_coordinates() {
    use pi_tui::backend::event::MouseButton as CtMouseButton;
    let translate = |kind: MouseEventKind| {
        App::translate_event(CtEvent::Mouse(MouseEvent {
            kind,
            column: 7,
            row: 3,
            modifiers: KeyModifiers::SHIFT,
        }))
        .unwrap()
    };
    assert_eq!(
        translate(MouseEventKind::Down(CtMouseButton::Left)),
        InputEvent::gesture(MouseGesture::new(
            MouseGestureKind::Press(MouseButton::Left),
            7,
            3,
            false
        ))
    );
    assert_eq!(
        translate(MouseEventKind::Up(CtMouseButton::Left)),
        InputEvent::gesture(MouseGesture::new(
            MouseGestureKind::Release(MouseButton::Left),
            7,
            3,
            false
        ))
    );
    assert_eq!(
        translate(MouseEventKind::Drag(CtMouseButton::Left)),
        InputEvent::gesture(MouseGesture::new(
            MouseGestureKind::Drag(MouseButton::Left),
            7,
            3,
            false
        ))
    );
    assert_eq!(
        translate(MouseEventKind::Moved),
        InputEvent::gesture(MouseGesture::new(MouseGestureKind::Move, 7, 3, false))
    );
}
