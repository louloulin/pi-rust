//! The modal overlays (`/model`, `/tree`, `/resume`, `/login`, `/settings`,
//! the extension dialogs) live in the **chat-input** region, not in a floating
//! box over the transcript.
//!
//! Upstream swaps each in for the editor: it clears `editorContainer` and adds
//! the component as the editor's replacement — `showSelector`
//! (`interactive-mode.ts:4539-4532`), `showSettingsSelector` (`:4554`), the
//! dialogs (`:5797-5798`, `:5823-5824`, `:5858-5859`). `ui.showOverlay` is
//! reached only through `showExtensionCustom` with `options.overlay === true`
//! (`:2805`), an explicit opt-in no built-in prompt uses. So the block grows
//! upward out of the composer's own rows.
//!
//! Three properties this suite pins, the first two found by driving the real
//! binary on a pseudo terminal (LUM-1235):
//!
//! 1. It is bottom-anchored to the composer and borrows transcript rows
//!    upward, so the 20-row startup header stays readable while `/model` is
//!    up. Two earlier ports both got this wrong: one anchored the overlay to
//!    the terminal origin (`area.y + 1`), the other parked it at the top of
//!    the message view — either way the picker floated over the transcript
//!    instead of standing in for the input.
//! 2. It blanks the rows it covers. A picker line is shorter than the
//!    transcript line underneath it, and ratatui only emits the cells a frame
//!    changed, so an unblanked row let the transcript bleed through the modal
//!    (`Pick a modelerrupt`, where `errupt` came from `Esc to interrupt`).
//! 3. It never reaches the status bar, however many items it has.

use std::sync::Arc;

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId, UiRequest};
use pi_tui::app::{App, AppConfig};
use pi_tui::dialog::Dialog;
use pi_tui::selector::{Selector, SelectorItem};
use pi_tui::settings::{SettingItem, SettingsList};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

const WIDTH: u16 = 80;
const HEIGHT: u16 = 40;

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
    let config = AppConfig {
        session_id: "selector-anchor".into(),
        // The driver turns the built-in header on; with it on, the picker has
        // to keep its hands off the rows above the transcript.
        startup_header: true,
        ..AppConfig::default()
    };
    App::new(&agent, config)
}

/// Fill the transcript with lines wider than the picker, so any unblanked cell
/// shows up as a `W` on the modal's row.
fn fill_transcript(app: &mut App) {
    for _ in 0..40 {
        app.info("W".repeat(200));
    }
}

fn render(app: &mut App) -> Buffer {
    let area = Rect::new(0, 0, WIDTH, HEIGHT);
    let mut buf = Buffer::empty(area);
    app.render_to_buffer(area, &mut buf);
    buf
}

fn row_text(buf: &Buffer, y: u16) -> String {
    (0..WIDTH)
        .map(|x| buf.cell((x, y)).expect("in bounds").symbol().to_string())
        .collect()
}

/// `(top row, height)` of the message viewport, as recorded by a render.
fn viewport(app: &mut App) -> (u16, u16) {
    let _ = render(app);
    (app.viewport_origin().1, app.viewport().1)
}

/// The row the status bar occupies — the one row the picker may not claim.
fn status_row(buf: &Buffer) -> u16 {
    (0..HEIGHT)
        .find(|y| row_text(buf, *y).contains("Faux"))
        .expect("the status bar is on screen")
}

fn selector() -> Selector {
    Selector::new(
        "Pick a model",
        vec![
            SelectorItem::new("model:alpha", "Alpha").with_description("alpha-inc"),
            SelectorItem::new("model:beta", "Beta").with_description("beta-inc"),
            SelectorItem::new("model:gamma", "Gamma").with_description("gamma-inc"),
        ],
    )
}

#[test]
fn opening_a_selector_leaves_every_row_above_the_message_view_untouched() {
    let mut app = app();
    fill_transcript(&mut app);
    let (top, _) = viewport(&mut app);
    // Batch 1.5: row 0 is the full-width `─` rule, the startup header now
    // starts at row 1. The overlay still has to leave everything above the
    // message view alone, so the loop walks `0..top + 1` to cover the rule
    // row plus every header row.
    let first_header_row = 1u16;
    assert!(
        top > 0 && row_text(&render(&mut app), first_header_row).trim_end() == "pi v0.1.0",
        "the startup header should push the view down, top={top}"
    );
    let before = render(&mut app);

    app.open_selector(selector());
    let after = render(&mut app);

    for y in 0..(top + 1) {
        assert_eq!(
            row_text(&after, y),
            row_text(&before, y),
            "row {y} is above the message view and must not be painted over"
        );
    }
}

#[test]
fn the_selector_stands_in_the_chat_input_row() {
    let mut app = app();
    fill_transcript(&mut app);
    let _ = viewport(&mut app);

    app.open_selector(selector());
    let after = render(&mut app);
    let status = status_row(&after);
    let (_, first, width, height) = app.selector_area();

    // The picker is the editor's replacement, so it ends on the row the
    // composer would have ended on and the status bar is untouched below it.
    assert_eq!(
        first + height,
        status,
        "the block sits flush above the status bar"
    );
    assert_eq!(width, WIDTH, "the block spans the viewport");
    assert_eq!(row_text(&after, first).trim_end(), "Pick a model");
    assert!(
        row_text(&after, first + 2)
            .trim_end()
            .starts_with("→ Alpha"),
        "the first item is selected, under the title and its rule: {:?}",
        row_text(&after, first + 2)
    );
    assert!(
        row_text(&after, first + 3).contains("Beta"),
        "{:?}",
        row_text(&after, first + 3)
    );
}

#[test]
fn selector_rows_are_blanked_before_they_are_painted() {
    let mut app = app();
    fill_transcript(&mut app);
    let _ = viewport(&mut app);

    app.open_selector(selector());
    let after = render(&mut app);
    let (_, first, _, height) = app.selector_area();

    // Title + separator + three items.
    for offset in 0..height {
        let row = row_text(&after, first + offset);
        assert!(
            !row.contains('W'),
            "transcript text bled through the selector at row {}: {row:?}",
            first + offset
        );
    }
}

#[test]
fn a_long_selector_grows_upward_and_stops_below_the_status_bar() {
    let mut app = app();
    fill_transcript(&mut app);
    let (top, _) = viewport(&mut app);

    // Far more items than the composer has room for: the block borrows
    // transcript rows upward and must stop at the view's top edge instead of
    // running into the header above or the status bar below.
    let items: Vec<_> = (0..40)
        .map(|i| SelectorItem::new(format!("model:{i}"), format!("Item {i}")))
        .collect();
    app.open_selector(Selector::new("Pick a model", items).with_max_visible(40));
    let after = render(&mut app);
    let status = status_row(&after);
    let (_, first, _, height) = app.selector_area();

    assert_eq!(
        first, top,
        "the block grows upward until it reaches the view's top row {top}"
    );
    assert_eq!(
        first + height,
        status,
        "and stops flush above the status bar"
    );
    let painted = (0..height)
        .filter(|offset| row_text(&after, first + offset).contains("Item "))
        .count();
    assert!(painted > 0, "the picker should still paint rows");
    assert_eq!(
        painted, 31,
        "the tail is dropped, not wrapped into the status bar"
    );
}

/// The API-key prompt `/login` raises: a title, the value, and a hint row
/// (`interactive/login.rs:420`).
fn api_key_dialog() -> Dialog {
    let (tx, _rx) = tokio::sync::oneshot::channel();
    Dialog::new(
        UiRequest::Input {
            title: "Enter the API key for MiniMax CN".into(),
            placeholder: Some("sk-…".into()),
        },
        tx,
    )
    .masked(true)
}

fn settings() -> SettingsList {
    SettingsList::new(
        vec![
            SettingItem::new("autocompact", "Auto-compact")
                .with_description("Compact the context automatically")
                .with_values(["true", "false"], "true"),
            SettingItem::new("theme", "Theme").with_values(["dark", "light"], "dark"),
        ],
        10,
    )
    .searchable(true)
}

/// Properties 1–3 for whichever modal is open: bottom-anchored and flush above
/// the status bar, blanking the rows it covers, and leaving the header above the
/// message view alone.
#[test]
fn a_dialog_stands_in_the_chat_input_row() {
    let mut app = app();
    fill_transcript(&mut app);
    let _ = viewport(&mut app);

    assert!(app.open_dialog(api_key_dialog()));
    let after = render(&mut app);
    let status = status_row(&after);
    let (_, first, width, height) = app.dialog_area();

    assert_eq!(
        first + height,
        status,
        "the dialog stands in for the composer rather than floating over the transcript"
    );
    assert_eq!(width, WIDTH);
    assert!(
        row_text(&after, first).contains("Enter the API key"),
        "the title is the first dialog row: {:?}",
        row_text(&after, first)
    );
}

#[test]
fn the_settings_list_stands_in_the_chat_input_row() {
    let mut app = app();
    fill_transcript(&mut app);
    let _ = viewport(&mut app);

    app.open_settings(settings());
    let after = render(&mut app);
    let status = status_row(&after);
    let (_, first, width, height) = app.settings_area();

    assert_eq!(width, WIDTH);
    assert_eq!(first + height, status, "flush above the status bar");
    assert!(
        row_text(&after, first).starts_with('>'),
        "the search line is the first overlay row: {:?}",
        row_text(&after, first)
    );
}

#[test]
fn a_long_dialog_borrows_rows_upward_and_stops_below_the_status_bar() {
    let mut app = app();
    fill_transcript(&mut app);
    let (top, _) = viewport(&mut app);

    // A confirm body long enough to fill the whole viewport, so the block has
    // to borrow transcript rows and stop at the view's top edge.
    let (tx, _rx) = tokio::sync::oneshot::channel();
    // `wrap` is word-based, so a single long run stays one line; hard breaks
    // are what actually make the body tall.
    let body = (0..80)
        .map(|_| "W".repeat(200))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(app.open_dialog(Dialog::new(
        UiRequest::Confirm {
            title: "Delete files?".into(),
            body,
        },
        tx,
    )));
    let after = render(&mut app);
    let status = status_row(&after);
    let (_, first, _, height) = app.dialog_area();

    assert_eq!(first, top, "the block grows up to the view's top row {top}");
    assert_eq!(
        first + height,
        status,
        "and stops flush above the status bar"
    );
}

#[test]
fn every_modal_leaves_the_header_above_the_message_view_untouched() {
    for which in 0..3 {
        let mut app = app();
        fill_transcript(&mut app);
        let (top, _) = viewport(&mut app);
        let before = render(&mut app);

        match which {
            0 => {
                assert!(app.open_dialog(api_key_dialog()));
            }
            1 => app.open_settings(settings()),
            _ => app.open_selector(selector()),
        }
        let after = render(&mut app);

        for y in 0..(top + 1) {
            assert_eq!(
                row_text(&after, y),
                row_text(&before, y),
                "modal {which} painted over row {y}, above the message view"
            );
        }
    }
}
