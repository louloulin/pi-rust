//! The interactive loop's frame-reuse rule.
//!
//! `interactive_loop::run_loop` renders the [`App`] into an owned
//! [`Buffer`] and only hands it to the terminal when that buffer differs
//! from the one already on screen. The point is to stop standing idle from
//! writing an identical escape sequence every 50 ms — 1862 bytes per 5 s,
//! against 0 for the TypeScript build before the change
//! (`docs/parity/tui-idle-traffic.json`).
//!
//! Two things have to hold for that to be safe, and neither is visible in
//! the byte count:
//!
//! 1. **Idle really is idle.** If `render_to_buffer` produced a different
//!    grid on every tick with no input, the skip would never fire and the
//!    optimization would be a no-op; worse, if it produced the same grid
//!    while some *other* channel (a spinner, a caret) was mid-animation, the
//!    screen would freeze. So the first test pins the frame to a fixed
//!    point, and the second pins that typing still moves it.
//! 2. **The copy is lossless.** The loop paints by cloning the owned
//!    buffer's cells into ratatui's frame rather than by re-running the App's
//!    render inside the closure (which would render twice per changed frame,
//!    the thing the interval gate exists to avoid). A dropped style or a
//!    stale cell there would be invisible until a themed screen came up.

use std::sync::Arc;

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId};
use pi_tui::app::{App, AppConfig};
use pi_tui::input::{InputEvent, Key};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

const COLS: u16 = 78;
const ROWS: u16 = 14;

fn area() -> Rect {
    Rect::new(0, 0, COLS, ROWS)
}

fn faux_model() -> Model {
    Model {
        provider: ProviderId::new("faux"),
        id: "faux-model".into(),
        api: Api::Faux,
        label: None,
        context_window: 8_192,
        max_output_tokens: 1_024,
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
            session_id: "frame-reuse".into(),
            ..AppConfig::default()
        },
    )
}

/// One row of a buffer as plain text, so a failure names a line rather than
/// a byte offset.
fn row(buf: &Buffer, y: u16) -> String {
    let mut text = String::new();
    for x in 0..COLS {
        let Some(cell) = buf.cell((x, y)) else {
            break;
        };
        text.push_str(cell.symbol());
    }
    text
}

fn render(app: &mut App) -> Buffer {
    let mut buf = Buffer::empty(area());
    app.render_to_buffer(area(), &mut buf);
    buf
}

#[test]
fn an_idle_app_renders_the_same_frame_twice() {
    let mut app = app();
    let first = render(&mut app);
    let second = render(&mut app);

    // The loop skips the terminal write exactly when these two are equal, so
    // an idle render that drifts would silently turn the optimization back
    // into the traffic it was meant to remove.
    assert_eq!(
        first.area, second.area,
        "an idle tick must not change the painted area"
    );
    assert_eq!(
        first.content,
        second.content,
        "an idle tick must not change any cell; row 0 went from {:?} to {:?}",
        row(&first, 0),
        row(&second, 0)
    );
}

#[test]
fn typing_moves_the_frame_off_its_fixed_point() {
    let mut app = app();
    let idle = render(&mut app);
    app.step(InputEvent::Key(Key::char('h')));
    app.step(InputEvent::Key(Key::char('i')));
    let typed = render(&mut app);

    assert_ne!(
        idle.content, typed.content,
        "a keystroke must change the frame, or the composer would never repaint"
    );
    // The composer sits above the status bar rather than on a row this test
    // should hard-code, so search the whole frame.
    let painted: Vec<String> = (0..ROWS).map(|y| row(&typed, y)).collect();
    assert!(
        painted
            .iter()
            .any(|line| line.contains('h') && line.contains('i')),
        "the typed characters have to reach the composer; frame =\n{}",
        painted.join("\n")
    );
}

/// The copy the loop performs inside `Terminal::draw`.
fn copy_like_the_loop(next: &Buffer, target: &mut Buffer) {
    if target.area == next.area {
        target.content.clone_from_slice(&next.content);
    } else {
        *target = next.clone();
    }
}

#[test]
fn copying_a_frame_into_the_frame_buffer_is_lossless() {
    let mut app = app();
    let source = render(&mut app);
    let mut copied = Buffer::empty(area());
    copy_like_the_loop(&source, &mut copied);

    assert_eq!(copied.area, source.area);
    assert_eq!(
        copied.content, source.content,
        "symbols, styles and modifiers all have to survive the copy"
    );
    // `Cell` equality already covers fg/bg/underline/modifier, so assert the
    // rendered frame really does carry a style: otherwise this test could
    // stay green against a regression that dropped styling wholesale.
    let styled = source
        .content
        .iter()
        .filter(|cell| {
            cell.fg != ratatui::style::Color::Reset
                || cell.bg != ratatui::style::Color::Reset
                || cell.modifier != ratatui::style::Modifier::empty()
        })
        .count();
    assert!(
        styled > 0,
        "the rendered frame is expected to carry styling; if it no longer \
         does, this test can no longer see a style-only regression"
    );
}

#[test]
fn a_resize_taken_mid_render_falls_back_to_a_wholesale_copy() {
    // `Terminal::size()` and the frame ratatui hands the closure are two
    // separate reads of the same tty. When a resize lands between them the
    // areas disagree and the same-area fast path would be wrong.
    let mut app = app();
    let mut rendered = render(&mut app);
    let resized = Rect::new(0, 0, COLS, ROWS + 3);
    rendered.area = resized;
    rendered.content.resize(
        (resized.width * resized.height) as usize,
        ratatui::buffer::Cell::EMPTY,
    );

    let mut target = Buffer::empty(area());
    copy_like_the_loop(&rendered, &mut target);

    assert_eq!(target.area, resized);
    assert_eq!(target.content, rendered.content);
}
