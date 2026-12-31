//! Mouse-wheel scrolling in the fullscreen [`App`].
//!
//! The alternate screen hides the terminal's own scrollback, so the App owns
//! scrolling. Upstream enables mouse capture for every alt-screen session
//! (`packages/tui/src/tui-alt-screen.ts:168,265,353-362`) and routes the wheel
//! to the scroll view under the pointer (`:973-984`), with one line per notch
//! and an Alt multiplier of 5 (`:75,264,968-971`). These tests cover the
//! component half of that path: the crossterm → [`InputEvent`] translation
//! and the viewport mutation `App::step` performs.

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId};
use pi_tui::app::{App, AppConfig, StepOutcome};
use pi_tui::backend::event::{Event as CtEvent, KeyModifiers, MouseEvent, MouseEventKind};
use pi_tui::input::{InputEvent, MouseButton, MouseGesture, MouseGestureKind};
use pi_tui::message::ToolBlock;
use pi_tui::selector::{Selector, SelectorItem};
use pi_tui::styled::{SpanStyle, StyledLine, StyledSpan};
use pi_tui::theme::ThemeColor;

const WIDTH: u16 = 40;
/// Snapshot height; the message viewport is this minus the status bar, the
/// composer's two `─` rule rows, the prompt row, and the Batch 1.5 top `─`
/// rule (painted above every other chrome region), i.e. `HEIGHT - 5` = 6
/// rows (the composer paints a rule above *and* below its body).
const HEIGHT: u16 = 11;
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

fn app() -> App {
    let agent = Agent::new(AgentOptions::new(
        faux_model(),
        std::sync::Arc::new(FauxProvider::default()),
        "you are pi",
    ));
    App::new(
        &agent,
        AppConfig {
            session_id: "mouse".into(),
            ..AppConfig::default()
        },
    )
}

/// Fill the log with `count` one-line items, then render once so the App
/// knows its viewport.
fn app_with_lines(count: usize) -> App {
    let mut app = app();
    for i in 0..count {
        app.info(format!("line {i}"));
    }
    // Render once so `max_scroll` sees the viewport height.
    let _ = app.render_snapshot(WIDTH, HEIGHT);
    app
}

/// Every log item is an info block, and info blocks are boxed: upstream's
/// `Box(paddingX, 1, bgFn)` adds one blank bg-painted row above and below the
/// body, so a one-line `line i` occupies transcript rows `3i`, `3i+1`, `3i+2`.
const ROWS_PER_ITEM: usize = 3;

/// The message viewport's rows, trimmed. Row 0 of the snapshot is the
/// full-width `─` rule (Batch 1.5); the viewport starts at row 1.
fn visible_rows(app: &App) -> Vec<String> {
    app.render_snapshot(WIDTH, HEIGHT)
        .lines
        .iter()
        .skip(1)
        .take(VIEWPORT)
        .map(|l| l.trim().to_string())
        .collect()
}

fn mouse(kind: MouseEventKind, modifiers: KeyModifiers) -> CtEvent {
    CtEvent::Mouse(MouseEvent {
        kind,
        column: 1,
        row: 1,
        modifiers,
    })
}

#[test]
fn scroll_up_and_down_translate_to_mouse_events() {
    assert_eq!(
        App::translate_event(mouse(MouseEventKind::ScrollUp, KeyModifiers::NONE)).unwrap(),
        InputEvent::wheel(true, false, 1, 1)
    );
    assert_eq!(
        App::translate_event(mouse(MouseEventKind::ScrollDown, KeyModifiers::NONE)).unwrap(),
        InputEvent::wheel(false, false, 1, 1)
    );
    assert_eq!(
        App::translate_event(mouse(MouseEventKind::ScrollUp, KeyModifiers::ALT)).unwrap(),
        InputEvent::wheel(true, true, 1, 1)
    );
}

#[test]
fn non_wheel_mouse_events_translate_to_gestures() {
    // Clicks / moves / drags reach the App as gestures; the App turns the
    // left-button ones into a chat-log text selection (see
    // `tests/mouse_selection.rs`).
    let expect = |kind: MouseEventKind, gesture: MouseGestureKind| {
        assert_eq!(
            App::translate_event(mouse(kind, KeyModifiers::NONE)).unwrap(),
            InputEvent::MouseGesture(MouseGesture::new(gesture, 1, 1, false)),
            "{kind:?}"
        );
    };
    expect(
        MouseEventKind::Down(pi_tui::backend::event::MouseButton::Left),
        MouseGestureKind::Press(MouseButton::Left),
    );
    expect(
        MouseEventKind::Up(pi_tui::backend::event::MouseButton::Left),
        MouseGestureKind::Release(MouseButton::Left),
    );
    expect(MouseEventKind::Moved, MouseGestureKind::Move);
    expect(
        MouseEventKind::Drag(pi_tui::backend::event::MouseButton::Left),
        MouseGestureKind::Drag(MouseButton::Left),
    );
    expect(
        MouseEventKind::Down(pi_tui::backend::event::MouseButton::Right),
        MouseGestureKind::Press(MouseButton::Right),
    );

    // The Alt modifier rides along on gestures too.
    assert_eq!(
        App::translate_event(mouse(MouseEventKind::Moved, KeyModifiers::ALT)).unwrap(),
        InputEvent::MouseGesture(MouseGesture::new(MouseGestureKind::Move, 1, 1, true))
    );
}

#[test]
fn wheel_moves_one_line_per_notch() {
    let mut app = app_with_lines(40);
    assert!(app.messages().is_following());
    // The composer paints a rule above and below its body, plus the Batch 1.5
    // top rule, so the viewport is 6 rows of the 11-row frame. 40 boxed items
    // fill 120 transcript rows, so the tail window starts on block 38's top
    // pad row and shows `line 38` and `line 39`.
    assert_eq!(visible_rows(&app), ["", "line 38", "", "", "line 39", ""]);

    assert_eq!(
        app.step(InputEvent::wheel(true, false, 0, 0)),
        StepOutcome::Redraw
    );
    assert_eq!(app.messages().scroll_offset(), 1);
    // One row up: the window now starts on block 37's bottom pad row.
    assert_eq!(visible_rows(&app), ["", "", "line 38", "", "", "line 39"]);
    assert!(!app.messages().is_following());

    assert_eq!(
        app.step(InputEvent::wheel(false, false, 0, 0)),
        StepOutcome::Redraw
    );
    // Back at the tail the viewport re-attaches to new output.
    assert_eq!(app.messages().scroll_offset(), 0);
    assert!(app.messages().is_following());
    assert_eq!(visible_rows(&app), ["", "line 38", "", "", "line 39", ""]);
}

#[test]
fn alt_wheel_multiplies_the_step() {
    let mut app = app_with_lines(40);

    assert_eq!(
        app.step(InputEvent::wheel(true, true, 0, 0)),
        StepOutcome::Redraw
    );
    assert_eq!(app.messages().scroll_offset(), 5);
    // 5 rows up from the tail window: a 3-row item means the window lands
    // mid-item, opening on line 36's glyph and closing on item 37's pad row.
    assert_eq!(visible_rows(&app), ["line 36", "", "", "line 37", "", ""]);

    // The remaining notches keep stepping 5 rows until the overscroll clamps at
    // the top instead of wrapping. 40 boxed items fill 120 transcript rows and
    // the viewport holds 6, so the maximum scroll offset is 114.
    for expected in [
        10, 15, 20, 25, 30, 35, 40, 45, 50, 55, 60, 65, 70, 75, 80, 85, 90, 95, 100, 105, 110, 114,
    ] {
        assert_eq!(
            app.step(InputEvent::wheel(true, true, 0, 0)),
            StepOutcome::Redraw
        );
        assert_eq!(app.messages().scroll_offset(), expected);
    }
    assert_eq!(visible_rows(&app), ["", "line 0", "", "", "line 1", ""]);

    // Already at the top — no redraw.
    assert_eq!(
        app.step(InputEvent::wheel(true, true, 0, 0)),
        StepOutcome::Idle
    );
}

#[test]
fn wheel_clamps_at_both_ends() {
    // 10 boxed items fill 30 transcript rows; the 6-row viewport leaves 24
    // rows of scrollback.
    let mut app = app_with_lines(10);

    for expected in 1..=24 {
        assert_eq!(
            app.step(InputEvent::wheel(true, false, 0, 0)),
            StepOutcome::Redraw
        );
        assert_eq!(app.messages().scroll_offset(), expected);
    }
    assert_eq!(visible_rows(&app), ["", "line 0", "", "", "line 1", ""]);
    assert_eq!(
        app.step(InputEvent::wheel(true, false, 0, 0)),
        StepOutcome::Idle
    );

    for _ in 0..24 {
        assert_eq!(
            app.step(InputEvent::wheel(false, false, 0, 0)),
            StepOutcome::Redraw
        );
    }
    assert!(app.messages().is_following());
    assert_eq!(
        app.step(InputEvent::wheel(false, false, 0, 0)),
        StepOutcome::Idle
    );
}

#[test]
fn an_open_modal_does_not_scroll_the_log_behind_it() {
    // Selectors and dialogs own the pointer as well as the keyboard until
    // they close, matching the App's "an open modal owns the input" rule.
    let mut app = app_with_lines(40);
    app.open_selector(Selector::new(
        "models",
        vec![SelectorItem::new("model:faux", "faux")],
    ));

    assert_eq!(
        app.step(InputEvent::wheel(true, false, 0, 0)),
        StepOutcome::Idle
    );
    assert_eq!(app.messages().scroll_offset(), 0);
    assert!(app.messages().is_following());
}

#[test]
fn wheel_moves_multiple_lines_like_page_keys_and_leaves_the_editor_untouched() {
    // The editor must not consume the wheel: the prompt text and cursor are
    // unchanged after scrolling.
    let mut app = app_with_lines(40);
    app.prompt_mut().editor_mut().insert_str("hello");
    app.step(InputEvent::wheel(true, false, 0, 0));

    assert_eq!(app.prompt().text(), "hello");
    assert_eq!(app.prompt_mut().editor_mut().cursor(), 5);
    assert!(!app.messages().is_following());
    assert_eq!(app.messages().scroll_offset(), 1);

    // Scrolling one wheel notch at a time reaches the top like `page_up`
    // would, just without the viewport-sized jump. 40 boxed items fill
    // `40 * ROWS_PER_ITEM` transcript rows, minus the viewport.
    for _ in 0..(40 * ROWS_PER_ITEM - VIEWPORT) {
        app.step(InputEvent::wheel(true, false, 0, 0));
    }
    assert_eq!(visible_rows(&app), ["", "line 0", "", "", "line 1", ""]);
}

#[test]
fn wheel_over_a_tool_block_scrolls_instead_of_toggling_it() {
    // Tool blocks are click-targets for expansion, but the wheel is still a
    // scroll: only the left button toggles.
    let mut app = app_with_lines(40);
    app.messages_mut()
        .start_tool_execution("call-1", "bash", "{\"command\":\"echo hi\"}");
    let body: Vec<StyledLine> = (0..10)
        .map(|i| {
            vec![StyledSpan::new(
                format!("bash-line-{i}"),
                SpanStyle::fg(ThemeColor::ToolOutput),
            )]
        })
        .collect();
    app.messages_mut().finish_tool_execution_with_lines(
        "call-1",
        1,
        "hi",
        false,
        Some(ToolBlock::new(Vec::new(), body)),
    );
    let _ = app.render_snapshot(WIDTH, HEIGHT);

    assert_eq!(app.messages().scroll_offset(), 0);
    assert!(!app.tools_expanded());
    assert_eq!(
        app.step(InputEvent::wheel(true, false, 0, 0)),
        StepOutcome::Redraw
    );
    assert_eq!(app.messages().scroll_offset(), 1);
    assert!(!app.tools_expanded(), "the wheel must not toggle expansion");
}
