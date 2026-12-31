//! Chat-log scrolling in the fullscreen [`App`].
//!
//! The interactive TUI runs on the alternate screen, so the terminal's own
//! scrollback is unavailable — the App has to own scrolling. These tests
//! drive the real key path (`step_key`) and assert on the rendered snapshot,
//! covering the upstream `tui.altScreen.pageUp` / `pageDown` / `top` /
//! `bottom` bindings (`packages/tui/src/keybindings.ts:159-165,208-209`) and
//! the "detached viewport keeps its position while output streams" rule.

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId};
use pi_tui::app::{App, AppConfig, StepOutcome};
use pi_tui::input::{Key, KeyCode, KeyModifiers};

const WIDTH: u16 = 40;
/// Snapshot height; the message viewport is this minus the status bar, the
/// prompt row, its two border rows, and the Batch 1.5 top `─` rule (painted
/// above every other chrome region), i.e. 5 rows.
const HEIGHT: u16 = 10;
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
            session_id: "scroll".into(),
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
    let _ = app.render_snapshot(WIDTH, HEIGHT);
    app
}

/// Every log item is an info block, and info blocks are boxed: upstream's
/// `Box(paddingX, 1, bgFn)` adds one blank bg-painted row above and below the
/// body, so a one-line `line i` occupies rows `3i`, `3i+1`, `3i+2`. The
/// viewport therefore shows two blank pad rows between consecutive log lines.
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

/// Height the page-scroll tests drive. A 5-row viewport is too small for the
/// page overlap to mean anything: `max(1, h - 4)` collapses to a 1-line
/// page, so every PageUp there exercises the clamp rather than the overlap.
/// The dedicated small-viewport case lives in
/// [`page_scroll_collapses_to_one_row_on_a_tiny_viewport`].
const PAGE_HEIGHT: u16 = 25;
const PAGE_VIEWPORT: usize = (PAGE_HEIGHT - 5) as usize;
/// Rows one `PageUp` / `PageDown` moves: the viewport minus the four rows it
/// re-shows (`PAGE_SCROLL_OVERLAP`, upstream
/// `packages/tui/src/tui-alt-screen.ts:74`).
const PAGE: usize = PAGE_VIEWPORT - 4;

fn app_at(count: usize, height: u16) -> App {
    let mut app = app();
    for i in 0..count {
        app.info(format!("line {i}"));
    }
    let _ = app.render_snapshot(WIDTH, height);
    app
}

fn key(code: KeyCode) -> Key {
    Key::new(code, KeyModifiers::NONE)
}

fn ctrl_key(code: KeyCode) -> Key {
    Key::new(code, KeyModifiers::CONTROL)
}

fn window_at(app: &App, height: u16, viewport: usize) -> Vec<String> {
    app.render_snapshot(WIDTH, height)
        .lines
        .iter()
        .skip(1)
        .take(viewport)
        .map(|l| l.trim().to_string())
        .collect()
}

/// The rows a `viewport`-tall window shows when the log's tail sits `start`
/// rows above the end. Item `i` owns transcript rows `3i..=3i+2` (box pad,
/// body, box pad), so window row `r` is `"line i"` exactly when
/// `(start + r) % 3 == 1`. Expressed as a function so a test states *where*
/// the window landed rather than transcribing 20 pad/body rows.
fn window(start: usize, viewport: usize) -> Vec<String> {
    (start..start + viewport)
        .map(|row| {
            if row % ROWS_PER_ITEM == 1 {
                format!("line {}", row / ROWS_PER_ITEM)
            } else {
                String::new()
            }
        })
        .collect()
}

#[test]
fn page_up_and_down_move_by_one_page_minus_the_overlap() {
    // 40 boxed items fill 120 transcript rows, so a 20-row viewport opens
    // mid-item and the tail window starts part-way through item 33.
    let mut app = app_at(40, PAGE_HEIGHT);
    assert_eq!(app.messages().scroll_offset(), 0);
    assert!(app.messages().is_following());
    assert_eq!(
        window_at(&app, PAGE_HEIGHT, PAGE_VIEWPORT),
        window(100, PAGE_VIEWPORT)
    );

    // One page is 16 rows, not 20: the previous screen's last four rows stay
    // on screen so the eye keeps an anchor. Without the overlap a keypress
    // would blank the viewport and force the reader to re-find their place.
    assert_eq!(app.step_key(key(KeyCode::PageUp)), StepOutcome::Redraw);
    assert_eq!(app.messages().scroll_offset(), PAGE);
    assert_eq!(
        window_at(&app, PAGE_HEIGHT, PAGE_VIEWPORT),
        window(84, PAGE_VIEWPORT)
    );
    assert!(!app.messages().is_following());

    assert_eq!(app.step_key(key(KeyCode::PageUp)), StepOutcome::Redraw);
    assert_eq!(app.messages().scroll_offset(), 2 * PAGE);
    assert_eq!(
        window_at(&app, PAGE_HEIGHT, PAGE_VIEWPORT),
        window(68, PAGE_VIEWPORT)
    );

    assert_eq!(app.step_key(key(KeyCode::PageDown)), StepOutcome::Redraw);
    assert_eq!(app.messages().scroll_offset(), PAGE);
    assert_eq!(
        window_at(&app, PAGE_HEIGHT, PAGE_VIEWPORT),
        window(84, PAGE_VIEWPORT)
    );

    assert_eq!(app.step_key(key(KeyCode::PageDown)), StepOutcome::Redraw);
    // Back at the tail the viewport re-attaches to new output.
    assert_eq!(app.messages().scroll_offset(), 0);
    assert!(app.messages().is_following());
    assert_eq!(
        window_at(&app, PAGE_HEIGHT, PAGE_VIEWPORT),
        window(100, PAGE_VIEWPORT)
    );
}

#[test]
fn page_scroll_collapses_to_one_row_on_a_tiny_viewport() {
    // The `max(1, ...)` guard. A 5-row viewport minus the 4-row overlap
    // would be zero, which `scroll_viewport_up(0)` would treat as "no
    // movement" — so a very short transcript would swallow PageUp entirely.
    let mut app = app_with_lines(40);
    assert_eq!(app.message_full_page(), 1);

    assert_eq!(app.step_key(key(KeyCode::PageUp)), StepOutcome::Redraw);
    assert_eq!(app.messages().scroll_offset(), 1);
    assert_eq!(visible_rows(&app), ["", "line 38", "", "", "line 39"]);
}

#[test]
fn page_scroll_clamps_at_both_ends() {
    let mut app = app_at(10, PAGE_HEIGHT);
    // 10 boxed items fill 30 transcript rows; the 20-row viewport leaves 10
    // rows of scrollback, so a single 16-row PageUp already hits the top.
    assert_eq!(app.step_key(key(KeyCode::PageUp)), StepOutcome::Redraw);
    assert_eq!(app.messages().scroll_offset(), 10);
    assert_eq!(
        window_at(&app, PAGE_HEIGHT, PAGE_VIEWPORT),
        window(0, PAGE_VIEWPORT)
    );
    // Already at the top — nothing to redraw.
    assert_eq!(app.step_key(key(KeyCode::PageUp)), StepOutcome::Idle);
    // One PageDown walks the 10 rows of scrollback back to the tail.
    assert_eq!(app.step_key(key(KeyCode::PageDown)), StepOutcome::Redraw);
    assert_eq!(app.step_key(key(KeyCode::PageDown)), StepOutcome::Idle);
    assert!(app.messages().is_following());
}

#[test]
fn home_and_end_jump_to_the_extremes() {
    let mut app = app_at(40, PAGE_HEIGHT);

    assert_eq!(app.step_key(ctrl_key(KeyCode::Home)), StepOutcome::Redraw);
    assert_eq!(
        window_at(&app, PAGE_HEIGHT, PAGE_VIEWPORT),
        window(0, PAGE_VIEWPORT)
    );
    assert!(!app.messages().is_following());
    // Idempotent: a second Home is not a redraw.
    assert_eq!(app.step_key(ctrl_key(KeyCode::Home)), StepOutcome::Idle);

    // PageDown from the `scroll_to_top` sentinel must move, not stay stuck.
    let offset_at_top = app.messages().scroll_offset();
    assert_eq!(app.step_key(key(KeyCode::PageDown)), StepOutcome::Redraw);
    assert_eq!(app.messages().scroll_offset(), offset_at_top - PAGE);
    assert_eq!(
        window_at(&app, PAGE_HEIGHT, PAGE_VIEWPORT),
        window(PAGE, PAGE_VIEWPORT)
    );

    assert_eq!(app.step_key(ctrl_key(KeyCode::End)), StepOutcome::Redraw);
    assert_eq!(
        window_at(&app, PAGE_HEIGHT, PAGE_VIEWPORT),
        window(100, PAGE_VIEWPORT)
    );
    assert!(app.messages().is_following());
    assert_eq!(app.step_key(ctrl_key(KeyCode::End)), StepOutcome::Idle);
}

#[test]
fn ctrl_a_and_ctrl_e_still_reach_the_editor() {
    // Upstream shadows the *bare* Home/End bindings in fullscreen mode but
    // keeps the Ctrl+A / Ctrl+E aliases for the editor
    // (`packages/tui/src/keybindings.ts:99-103`).
    let mut app = app_with_lines(40);
    app.prompt_mut().editor_mut().insert_str("hello");
    assert_eq!(app.prompt().text(), "hello");

    app.step_key(Key::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
    assert_eq!(app.prompt_mut().editor_mut().cursor(), 0);
    assert_eq!(app.messages().scroll_offset(), 0);

    app.step_key(Key::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
    // The editor still owns the buffer text and cursor after both chords.
    assert_eq!(app.prompt().text(), "hello");
    assert_eq!(app.prompt_mut().editor_mut().cursor(), 5);
    // …and neither chord scrolled the log.
    assert_eq!(app.messages().scroll_offset(), 0);
    assert!(app.messages().is_following());
}

#[test]
fn detached_viewport_ignores_streaming_output() {
    let mut app = app_at(40, PAGE_HEIGHT);
    app.step_key(key(KeyCode::PageUp));
    let detached_top = window_at(&app, PAGE_HEIGHT, PAGE_VIEWPORT);
    let detached_offset = app.messages().scroll_offset();
    assert_eq!(detached_top, window(100 - PAGE, PAGE_VIEWPORT));

    // A streaming delta on the trailing item (new assistant block) and a
    // finalized message both arrive while the reader is scrolled back.
    app.messages_mut().begin_assistant_stream("faux-model");
    app.messages_mut().append_assistant_delta("thinking…");
    app.info("a new tool ran");

    // The offset from the tail grows by exactly the four added rows (one
    // assistant row, plus the info block's body and its two box pad rows),
    // which is what keeps the reader's text still. The viewport must stay
    // detached — a re-pin would jump back to the tail.
    assert_eq!(app.messages().scroll_offset(), detached_offset + 4);
    assert!(!app.messages().is_following());
    assert_eq!(
        window_at(&app, PAGE_HEIGHT, PAGE_VIEWPORT),
        detached_top,
        "the viewport must not jump to the tail while detached"
    );
}

#[test]
fn following_viewport_pins_to_new_output() {
    let mut app = app_with_lines(40);
    assert!(app.messages().is_following());

    app.info("last line");
    let snapshot = app.render_snapshot(WIDTH, HEIGHT);
    // Row 0 is the Batch 1.5 `─` rule; the viewport occupies rows 1..=VIEWPORT.
    // The newest block is the last thing in the transcript, so its bottom box
    // pad row is the final viewport row and its body sits one row above it.
    assert_eq!(snapshot.lines[VIEWPORT - 1].trim(), "last line");
    assert_eq!(app.messages().scroll_offset(), 0);
}

#[test]
fn scrolled_log_survives_a_resize() {
    let mut app = app_with_lines(40);
    app.step_key(key(KeyCode::PageUp));
    // Boxed blocks put a blank pad row first, so compare the transcript rows
    // the viewport is showing rather than its topmost (blank) row.
    let narrow_top = visible_rows(&app);

    // A resize narrows the log, so more lines wrap — the offset is still a
    // valid line count from the tail and must not panic or re-pin.
    let wide = app.render_snapshot(80, HEIGHT);
    assert_eq!(
        wide.lines
            .iter()
            .skip(1)
            .take(VIEWPORT)
            .map(|l| l.trim().to_string())
            .collect::<Vec<_>>(),
        narrow_top
    );
    assert!(!app.messages().is_following());
}

#[test]
fn scroll_keys_before_first_render_are_noops() {
    let mut app = app();
    app.info("only line");
    // No render yet → the viewport is unknown, so every scroll key is idle.
    assert_eq!(app.step_key(key(KeyCode::PageUp)), StepOutcome::Idle);
    assert_eq!(app.step_key(key(KeyCode::PageDown)), StepOutcome::Idle);
    assert_eq!(app.step_key(ctrl_key(KeyCode::Home)), StepOutcome::Idle);
    assert_eq!(app.step_key(ctrl_key(KeyCode::End)), StepOutcome::Idle);
    assert_eq!(app.messages().scroll_offset(), 0);
}

#[test]
fn clear_transcript_drops_the_log_and_repins() {
    let mut app = app_with_lines(40);
    app.step_key(key(KeyCode::PageUp));
    assert!(!app.messages().is_following());

    // `/clear`'s App-side path. `Ctrl+L` no longer reaches it: upstream binds
    // that chord to `app.model.select` and the driver claims it (LUM-1245).
    app.clear_transcript();
    assert!(app.messages().is_empty());
    assert!(app.messages().is_following());
    assert_eq!(app.messages().scroll_offset(), 0);
    // Empty log → nothing to scroll.
    assert_eq!(app.step_key(key(KeyCode::PageUp)), StepOutcome::Idle);
}
