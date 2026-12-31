//! Per-rectangle mouse dispatch to the open modal overlays — the Rust port of
//! upstream's `MouseRegion` / `dispatchMouseToOverlay` layer.
//!
//! Upstream gives an overlay's rectangle the mouse before the layout
//! underneath sees anything: `dispatchMouseToOverlay` walks
//! `renderedOverlayLayouts` topmost-first, skips rectangles that do not
//! contain the pointer, translates the screen coordinates into overlay-local
//! ones and reports a hit even when the component did not handle the event
//! (`packages/tui/src/tui.ts:824-847`,
//! `packages/tui/src/tui-alt-screen.ts:912-922`). A click that a component
//! handled clears the log selection (`tui-alt-screen.ts:1330-1339`).
//!
//! These tests pin the App-level contract: the gesture is consumed by the hit
//! region (no fall-through to the chat log), the region's owner receives
//! region-local coordinates, the rectangle edges are exclusive, the regions
//! follow the keyboard layer order, and a committed click clears a chat-log
//! selection without disturbing LUM-1124's copy-on-select behaviour.

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId, UiRequest};
use pi_tui::app::{App, AppConfig, StepOutcome};
use pi_tui::dialog::Dialog;
use pi_tui::input::{InputEvent, MouseButton, MouseGesture, MouseGestureKind};
use pi_tui::mouse_region::{MouseRegion, MouseRegionPoint};
use pi_tui::selector::{Selector, SelectorItem};
use pi_tui::settings::{SettingItem, SettingsList};
use ratatui::layout::Rect;

const WIDTH: u16 = 40;
/// Snapshot height. Row 0 is the full-width `─` top rule and the composer
/// paints a `─` rule above *and* below its prompt row, with the status bar
/// last — so the message viewport starts at row 1 and is `HEIGHT - 5` = 19
/// rows tall (rows 1..=19), tall enough that the settings overlay is not
/// clipped, so its rectangle really ends inside the viewport.
const HEIGHT: u16 = 24;
/// Rows the message viewport covers, starting at row 1.
const VIEWPORT_ROWS: u16 = HEIGHT - 5;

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
    let config = AppConfig {
        session_id: "mouse-region".into(),
        ..AppConfig::default()
    };
    App::new(&agent, config)
}

/// An App with a filled chat log, rendered once so `viewport` /
/// `viewport_origin` describe a real screen.
fn log_app() -> App {
    let mut app = app();
    for i in 0..40 {
        app.info(format!("line {i}"));
    }
    let _ = app.render_snapshot(WIDTH, HEIGHT);
    app
}

fn settings_items() -> Vec<SettingItem> {
    vec![
        SettingItem::new("autocompact", "Auto-compact").with_values(["true", "false"], "true"),
        SettingItem::new("theme", "Theme").with_values(["dark", "light"], "dark"),
        SettingItem::new("warnings", "Warnings").with_values(["on", "off"], "on"),
    ]
}

fn open_settings(app: &mut App) {
    app.open_settings(SettingsList::new(settings_items(), 10).searchable(true));
}

fn open_selector(app: &mut App) {
    app.open_selector(Selector::new(
        "models",
        vec![SelectorItem::new("model:faux", "faux")],
    ));
}

fn pending_confirm() -> Dialog {
    let (tx, _rx) = tokio::sync::oneshot::channel();
    Dialog::new(
        UiRequest::Confirm {
            title: "Delete files?".into(),
            body: "This cannot be undone.".into(),
        },
        tx,
    )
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

/// Select the first visible log line, the way a user drag-selects it.
fn select_a_line(app: &mut App) {
    // Every log item is an info block, and info blocks are boxed (upstream's
    // `Box(paddingX, 1, bgFn)`), so the 19-row tail viewport reads
    // `[pad(33), pad(34), line 34, pad(34), …]` and row 3 is the first row
    // that actually carries text.
    app.step(press(2, 3));
    app.step(drag(8, 3));
    assert!(app.has_selection(), "the drag must have selected something");
}

#[test]
fn the_open_modal_rectangles_describe_the_rendered_overlays() {
    let mut app = log_app();
    open_settings(&mut app);
    let snapshot = app.render_snapshot(WIDTH, HEIGHT);
    let (origin_x, _) = app.viewport_origin();

    let regions = app.mouse_regions();
    assert_eq!(regions.len(), 1, "only the settings modal is open");
    // `/settings` stands in for the editor, so its block is bottom-anchored to
    // the composer: it ends on the row the composer's own body would have
    // ended on and borrows transcript rows upward
    // (`interactive-mode.ts:4539-4532`).
    let (_, top, _, height) = app.settings_area();
    assert_eq!(
        regions[0].rect(),
        Rect::new(origin_x, top, WIDTH, height),
        "settings lines: {:?}",
        snapshot.settings_lines
    );
    assert_eq!(height as usize, snapshot.settings_lines.len());
    assert!(
        top + height < HEIGHT,
        "the status bar below the composer is not the modal's"
    );
}

#[test]
fn a_gesture_inside_a_modal_is_consumed_with_region_local_coordinates() {
    let mut app = log_app();
    open_settings(&mut app);
    let _ = app.render_snapshot(WIDTH, HEIGHT);

    let region = app.mouse_regions()[0];
    let rect = region.rect();
    // A cell inside the overlay maps into the overlay's own coordinates...
    let point = region
        .capture(MouseGesture::new(
            MouseGestureKind::Press(MouseButton::Left),
            rect.x + 4,
            rect.y + 1,
            false,
        ))
        .expect("the cell is inside the settings overlay");
    assert_eq!(point, MouseRegionPoint::new(4, 1));

    // ...and the App consumes the gesture there instead of handing it to the
    // chat log underneath: a drag inside the modal starts no selection.
    assert_eq!(app.step(press(rect.x + 4, rect.y + 1)), StepOutcome::Idle);
    assert_eq!(app.step(drag(rect.x + 8, rect.y + 1)), StepOutcome::Idle);
    assert!(!app.has_selection());
    assert_eq!(app.selection_text(), None);
}

#[test]
fn gestures_outside_every_modal_rectangle_are_still_swallowed() {
    let mut app = log_app();
    open_selector(&mut app);
    let _ = app.render_snapshot(WIDTH, HEIGHT);
    let rect = app.mouse_regions()[0].rect();
    // The selector stands in for the composer, so it ends on the row above
    // the status bar rather than starting just under the transcript.
    let (_, selector_y, _, selector_h) = app.selector_area();
    assert_eq!(rect.y, selector_y, "the region matches the painted block");
    assert_eq!(rect.height, selector_h);

    // Row 0 is above the modal, the last row is below it; neither reaches
    // the chat log.
    assert_eq!(app.step(press(2, 0)), StepOutcome::Idle);
    assert_eq!(app.step(drag(8, 0)), StepOutcome::Idle);
    for (x, y) in [
        (rect.x + 1, rect.y + rect.height),
        (rect.x + rect.width, rect.y + 1),
    ] {
        assert_eq!(app.step(press(x, y)), StepOutcome::Idle, "({x}, {y})");
        assert_eq!(app.step(release(x, y)), StepOutcome::Idle, "({x}, {y})");
    }
    assert!(!app.has_selection());
}

#[test]
fn a_click_inside_a_modal_clears_the_chat_log_selection() {
    let mut app = log_app();
    select_a_line(&mut app);
    open_settings(&mut app);
    let _ = app.render_snapshot(WIDTH, HEIGHT);
    let rect = app.mouse_regions()[0].rect();

    // Row 1 of the modal rect is the first item; clicking a non-item row
    // (the empty separator above the items) commits the click without
    // activating the row, so the chat-log selection is cleared by release.
    assert_eq!(app.step(press(rect.x + 3, rect.y)), StepOutcome::Idle);
    assert_eq!(
        app.step(release(rect.x + 3, rect.y)),
        StepOutcome::Redraw,
        "the committed click redraws without the highlight"
    );
    assert!(!app.has_selection());
    assert_eq!(app.selection_text(), None);
}

#[test]
fn a_selector_click_clears_the_chat_log_selection() {
    let mut app = log_app();
    select_a_line(&mut app);
    open_selector(&mut app);
    let _ = app.render_snapshot(WIDTH, HEIGHT);
    let rect = app.mouse_regions()[0].rect();

    app.step(press(rect.x + 2, rect.y + 1));
    assert_eq!(
        app.step(release(rect.x + 2, rect.y + 1)),
        StepOutcome::Redraw
    );
    assert!(!app.has_selection());
    assert!(app.selector_open(), "the click must not dismiss the modal");
}

#[test]
fn a_press_inside_a_modal_keeps_the_selection_until_the_release() {
    let mut app = log_app();
    select_a_line(&mut app);
    let selected = app.selection_text();
    open_settings(&mut app);
    let _ = app.render_snapshot(WIDTH, HEIGHT);
    let rect = app.mouse_regions()[0].rect();

    assert_eq!(app.step(press(rect.x + 3, rect.y + 1)), StepOutcome::Idle);
    assert_eq!(
        app.selection_text(),
        selected,
        "a press alone must not drop the selection"
    );
}

#[test]
fn a_click_only_commits_when_the_release_lands_on_the_press_cell() {
    let mut app = log_app();
    select_a_line(&mut app);
    let selected = app.selection_text();
    open_settings(&mut app);
    let _ = app.render_snapshot(WIDTH, HEIGHT);
    let rect = app.mouse_regions()[0].rect();
    let origin_y = app.viewport_origin().1;

    // Press on one cell, release on another inside the same modal: this is a
    // drag, not a click (`tui-alt-screen.ts:1312-1315`).
    app.step(press(rect.x + 3, rect.y + 1));
    assert_eq!(app.step(release(rect.x + 5, rect.y + 1)), StepOutcome::Idle);
    assert_eq!(app.selection_text(), selected);

    // The release after a press that missed every rectangle cannot clear
    // either. The press lands on the message viewport's last row, well
    // below the settings overlay.
    app.step(press(2, origin_y + VIEWPORT_ROWS - 1));
    assert_eq!(app.step(release(rect.x + 3, rect.y + 1)), StepOutcome::Idle);
    assert_eq!(app.selection_text(), selected);
}

#[test]
fn the_rectangle_edges_are_exclusive() {
    let mut app = log_app();
    select_a_line(&mut app);
    let selected = app.selection_text();
    open_settings(&mut app);
    let _ = app.render_snapshot(WIDTH, HEIGHT);
    let rect = app.mouse_regions()[0].rect();
    let (last_x, last_y) = (rect.x + rect.width - 1, rect.y + rect.height - 1);
    assert!(
        last_y < HEIGHT - 1,
        "the block must end above the status bar for the test to mean anything"
    );

    for (x, y) in [
        (rect.x + rect.width, rect.y + 1),
        (rect.x + 1, rect.y + rect.height),
    ] {
        app.step(press(x, y));
        assert_eq!(app.step(release(x, y)), StepOutcome::Idle, "({x}, {y})");
        assert_eq!(app.selection_text(), selected, "({x}, {y}) is outside");
    }

    // The last covered cell is inside, so a click there commits.
    app.step(press(last_x, last_y));
    assert_eq!(app.step(release(last_x, last_y)), StepOutcome::Redraw);
    assert!(!app.has_selection());
}

#[test]
fn a_modal_click_never_copies_and_copy_on_select_still_copies_once() {
    let mut app = log_app();
    select_a_line(&mut app);
    let selected = app.selection_text().expect("a selection");
    assert_eq!(app.step(release(8, 3)), StepOutcome::Idle);
    assert_eq!(
        app.take_clipboard_request().as_deref(),
        Some(selected.as_str()),
        "copy-on-select copies on the release that ends the drag"
    );
    assert!(app.has_selection(), "the selection stays visible");

    open_settings(&mut app);
    let _ = app.render_snapshot(WIDTH, HEIGHT);
    let rect = app.mouse_regions()[0].rect();
    app.step(press(rect.x + 3, rect.y + 1));
    app.step(release(rect.x + 3, rect.y + 1));

    assert_eq!(
        app.take_clipboard_request(),
        None,
        "clicking a modal must not queue another clipboard write"
    );
}

#[test]
fn modal_rectangles_follow_the_keyboard_layer_order() {
    let mut app = log_app();
    open_selector(&mut app);
    open_settings(&mut app);
    assert!(app.open_dialog(pending_confirm()));
    let snapshot = app.render_snapshot(WIDTH, HEIGHT);
    let (origin_x, _) = app.viewport_origin();

    let regions = app.mouse_regions();
    assert_eq!(regions.len(), 3, "one rectangle per open modal");
    let dialog = regions[0].rect();
    let settings = regions[1].rect();
    let selector = regions[2].rect();

    // `step_key` gives the dialog the keyboard first, then settings, then the
    // selector; mouse dispatch keeps that order, so the dialog is topmost.
    // All three stand in for the editor, so each rectangle is the one the
    // paint path recorded — none of them hangs off the viewport's top.
    let (dialog_x, dialog_y, _, dialog_h) = app.dialog_area();
    let (settings_x, settings_y, _, settings_h) = app.settings_area();
    let (selector_x, selector_y, _, selector_h) = app.selector_area();
    assert_eq!(
        (dialog.x, dialog.y, dialog.height),
        (dialog_x, dialog_y, dialog_h)
    );
    assert_eq!(
        (settings.x, settings.y, settings.height),
        (settings_x, settings_y, settings_h)
    );
    assert_eq!(
        (selector.x, selector.y, selector.height),
        (selector_x, selector_y, selector_h)
    );
    for rect in [dialog, settings, selector] {
        assert_ne!(rect.y, origin_x, "no modal hangs off the top row");
    }

    assert_eq!(dialog.height, snapshot.dialog_lines.len() as u16);
    assert_eq!(settings.height, snapshot.settings_lines.len() as u16);
    for rect in [dialog, settings, selector] {
        assert_eq!(rect.x, origin_x);
        assert_eq!(rect.width, WIDTH);
    }
}

#[test]
fn a_modal_rectangle_grows_upward_from_the_composer() {
    let mut app = log_app();
    // 40 items with descriptions render far more rows than the viewport has,
    // so the block borrows transcript rows upward and stops at the view's top.
    let items: Vec<SettingItem> = (0..40)
        .map(|i| {
            SettingItem::new(format!("item-{i}"), format!("Item {i}"))
                .with_description("A description that takes another row")
                .with_values(["on", "off"], "on")
        })
        .collect();
    app.open_settings(SettingsList::new(items, 100));
    let snapshot = app.render_snapshot(WIDTH, HEIGHT);
    let (_, origin_y) = app.viewport_origin();
    let (_, viewport_rows) = app.viewport();
    assert!(
        snapshot.settings_lines.len() as u16 > viewport_rows,
        "the fixture must overflow the viewport, or the test proves nothing"
    );

    let rect = app.mouse_regions()[0].rect();
    let (_, top, _, height) = app.settings_area();
    assert_eq!(rect.y, top);
    assert_eq!(rect.height, height);
    // Clipped at the message view's top, and stopping short of the composer's
    // bottom so the block never reaches the status bar.
    assert_eq!(top, origin_y, "the block grows up to the view's top row");
    assert!(
        top + height < HEIGHT,
        "the status bar stays below the block"
    );
}

#[test]
fn there_are_no_rectangles_before_the_first_render() {
    // A fresh App has no geometry yet, so nothing can be hit — but the open
    // modal still swallows the gesture.
    let mut fresh = app();
    open_settings(&mut fresh);
    assert!(fresh.mouse_regions().is_empty());
    assert_eq!(fresh.step(press(0, 0)), StepOutcome::Idle);
    assert_eq!(fresh.step(release(0, 0)), StepOutcome::Idle);
    assert!(!fresh.has_selection());
    assert!(fresh.settings_open());
}

#[test]
fn a_region_can_be_built_from_a_plain_rectangle() {
    // The public surface `pi-coding-agent` may reuse: an absolute rectangle
    // hit-tests against absolute cells.
    let region = MouseRegion::new(Rect::new(10, 4, 6, 3));
    assert_eq!(region.hit(10, 4), Some(MouseRegionPoint::new(0, 0)));
    assert_eq!(region.hit(15, 6), Some(MouseRegionPoint::new(5, 2)));
    assert_eq!(region.hit(16, 6), None);
    assert_eq!(region.hit(15, 7), None);
    assert!(!region.is_empty());
}
