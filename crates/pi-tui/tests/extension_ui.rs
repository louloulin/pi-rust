//! Integration coverage for the extension UI host surface: header, footer,
//! widgets, the custom editor region, and the `custom` overlay.
//!
//! The snapshot tests drive [`App::render_snapshot`] — the same flat render
//! path the `/transcript` export uses — so they pin the region *order* and the
//! height budget without a terminal. The behaviour tests drive
//! [`App::step_key`] and assert the keyboard priority plus the exact
//! `dispose` counts, which is what the extension bridge will rely on when a
//! JS factory is attached in the follow-up task.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pi_agent_core::{Agent, AgentOptions};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId};
use pi_tui::app::{App, AppConfig, StepOutcome};
use pi_tui::input::{Key, KeyCode, KeyModifiers};
use pi_tui::styled::SpanStyle;
use pi_tui::theme::{builtin_theme, ColorMode};
use pi_tui::{
    Component, CustomOptions, MessageItem, OverlayAnchor, TextComponent, ThemeColor,
    WidgetPlacement,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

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
        session_id: "extension-ui".into(),
        ..AppConfig::default()
    };
    App::new(&agent, config)
}

fn render(app: &mut App, width: u16, height: u16) -> Buffer {
    let area = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let mut buf = Buffer::empty(area);
    app.render_to_buffer(area, &mut buf);
    buf
}

fn style_at(buf: &Buffer, x: u16, y: u16) -> Style {
    buf.cell((x, y)).expect("cell in bounds").style()
}

fn line(app: &App, width: u16, height: u16, row: usize) -> String {
    app.render_snapshot(width, height).lines[row].clone()
}

/// A component that records the keys it saw, consumes exactly one of them,
/// and counts its `dispose` calls.
struct Probe {
    body: Vec<String>,
    consume: Option<Key>,
    disposed: Arc<AtomicUsize>,
    seen: Arc<Mutex<Vec<Key>>>,
}

impl Probe {
    fn new<I, S>(body: I, consume: Option<Key>) -> (Self, Arc<AtomicUsize>, Arc<Mutex<Vec<Key>>>)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let disposed = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                body: body.into_iter().map(Into::into).collect(),
                consume,
                disposed: disposed.clone(),
                seen: seen.clone(),
            },
            disposed,
            seen,
        )
    }
}

impl Component for Probe {
    fn render(&self, _width: u16) -> Vec<pi_tui::StyledLine> {
        TextComponent::new(self.body.clone()).render(0)
    }

    fn handle_input(&mut self, key: Key) -> bool {
        self.seen.lock().expect("probe lock").push(key);
        self.consume == Some(key)
    }

    fn dispose(&mut self) {
        self.disposed.fetch_add(1, Ordering::Relaxed);
    }
}

fn key(c: char) -> Key {
    Key::new(KeyCode::Char(c), KeyModifiers::NONE)
}

fn message_app() -> App {
    let mut app = app();
    app.messages_mut().push(MessageItem::user("hello"));
    app
}

#[test]
fn header_renders_above_the_message_view() {
    let mut app = message_app();
    app.set_header(Some(Box::new(TextComponent::new(["-- header --"]))));
    assert!(app.has_header());

    // Batch 1.5 spends row 0 on the full-width `─` rule, so the frame needs one
    // row more than before. The user message is boxed (upstream's
    // `Box(paddingX, 1, bgFn)`), so its one-line body takes three rows. Height
    // 9 → rule 1, status 1, the composer block 3 (top rule, body, bottom rule),
    // header 1, message 3.
    let snapshot = app.render_snapshot(30, 9);
    assert_eq!(snapshot.lines[1], "-- header --");
    assert_eq!(snapshot.lines[2].trim(), "", "the box's top pad row");
    assert_eq!(snapshot.lines[3].trim(), "hello");
    // The composer body is the row between the two `─` rules. With the `> `
    // label gone (TS parity) and with no placeholder (upstream's `Editor` has
    // none) nothing marks the row, so the App's recorded rectangle identifies
    // it and the row itself must be blank.
    assert_eq!(app.composer_area().1, 6, "the composer body row");
    assert!(
        snapshot.lines[6].trim().is_empty(),
        "the prompt stays below the message view, got {:?}",
        snapshot.lines[6]
    );

    // Dropping the header pulls the whole boxed block up one row, so the body
    // lands on row 2 with its pad rows on 1 and 3.
    app.clear_header();
    assert!(!app.has_header());
    assert_eq!(app.render_snapshot(30, 9).lines[2].trim(), "hello");
}

#[test]
fn footer_renders_below_the_status_bar() {
    let mut app = message_app();
    app.set_footer(Some(Box::new(TextComponent::new(["== footer =="]))));
    assert!(app.has_footer());

    // Batch 1.5 spends row 0 on the full-width `─` rule, so the frame needs one
    // row more than before: height 7 → rule 1, message 2, editor 1, status 1,
    // footer 1.
    let snapshot = app.render_snapshot(30, 7);
    assert_eq!(snapshot.lines[6], "== footer ==");
    assert!(
        snapshot.lines[5].contains("Faux"),
        "the status bar sits above the footer, got {:?}",
        snapshot.lines[5]
    );

    app.clear_footer();
    assert!(!app.has_footer());
    assert!(!app.render_snapshot(30, 7).lines[6].contains("footer"));
}

#[test]
fn above_and_below_widgets_wrap_the_editor_region() {
    let mut app = message_app();
    app.set_widget(
        "above".into(),
        Some(Box::new(TextComponent::new(["ABOVE"]))),
        WidgetPlacement::Above,
    );
    app.set_widget(
        "below".into(),
        Some(Box::new(TextComponent::new(["BELOW"]))),
        WidgetPlacement::Below,
    );

    // Batch 1.5 spends row 0 on the full-width `─` rule and the boxed user
    // message takes three rows, so the frame needs three rows more than
    // before: height 11 → rule 1, above spacer 1 (upstream `Spacer(1)` before
    // the widgets), above 1, message 3, composer block 3 (top rule, body,
    // bottom rule), below 1, status 1.
    let snapshot = app.render_snapshot(30, 11);
    assert_eq!(snapshot.lines[1].trim(), "", "leading widget spacer");
    assert_eq!(snapshot.lines[2], "ABOVE");
    assert_eq!(snapshot.lines[3].trim(), "", "the box's top pad row");
    assert_eq!(snapshot.lines[4].trim(), "hello");
    assert_eq!(
        app.composer_area().1,
        7,
        "editor body row: {:?}",
        snapshot.lines[7]
    );
    assert!(
        snapshot.lines[7].trim().is_empty(),
        "the editor body row is blank: {:?}",
        snapshot.lines[7]
    );
    assert_eq!(snapshot.lines[9], "BELOW");
    assert!(snapshot.lines[10].contains("Faux"));
}

#[test]
fn widgets_keep_insertion_order_and_replacement_moves_to_the_end() {
    let mut app = message_app();
    for (key, label, placement) in [
        ("a", "A", WidgetPlacement::Above),
        ("b", "B", WidgetPlacement::Above),
        ("c", "C", WidgetPlacement::Below),
        ("d", "D", WidgetPlacement::Above),
    ] {
        app.set_widget(
            key.into(),
            Some(Box::new(TextComponent::new([label]))),
            placement,
        );
    }

    // Batch 1.5 spends row 0 on the full-width `─` rule, so the frame needs one
    // row more than before: height 10 → rule 1, above 3, message 1, editor
    // block 3, below 1, status 1.
    let snapshot = app.render_snapshot(30, 11);
    assert_eq!(
        (
            snapshot.lines[2].as_str(),
            snapshot.lines[3].as_str(),
            snapshot.lines[4].as_str()
        ),
        ("A", "B", "D")
    );
    assert_eq!(snapshot.lines[9], "C");

    // Re-setting `b` replaces it and pushes it to the end of the order.
    app.set_widget(
        "b".into(),
        Some(Box::new(TextComponent::new(["B2"]))),
        WidgetPlacement::Above,
    );
    let snapshot = app.render_snapshot(30, 11);
    assert_eq!(
        (
            snapshot.lines[2].as_str(),
            snapshot.lines[3].as_str(),
            snapshot.lines[4].as_str()
        ),
        ("A", "D", "B2")
    );

    // Clearing one key leaves the rest in place.
    app.set_widget("a".into(), None, WidgetPlacement::Above);
    let snapshot = app.render_snapshot(30, 11);
    assert_eq!(
        (snapshot.lines[2].as_str(), snapshot.lines[3].as_str()),
        ("D", "B2")
    );
    assert_eq!(
        app.widget_keys(),
        vec![
            ("c".to_string(), WidgetPlacement::Below),
            ("d".to_string(), WidgetPlacement::Above),
            ("b".to_string(), WidgetPlacement::Above),
        ]
    );
}

#[test]
fn an_over_tall_region_is_truncated_and_the_message_view_survives() {
    let mut app = app();
    // An assistant line is unboxed, so it is the one transcript shape that
    // still fits the single row the layout leaves it when a header wants the
    // rest of the chrome.
    app.messages_mut().push(MessageItem::assistant("hello"));
    app.set_header(Some(Box::new(TextComponent::new([
        "h1", "h2", "h3", "h4", "h5", "h6", "h7", "h8", "h9", "h10",
    ]))));

    // Batch 1.5 spends row 0 on the full-width `─` rule, so height 9 → rule 1,
    // status 1, the composer's three rows (top rule, body, bottom rule) leave
    // 4 rows of chrome. The header claims 3 of them and the tail (h4..h10) is
    // dropped; the message keeps the last. The prompt is never one of them.
    let snapshot = app.render_snapshot(30, 9);
    assert_eq!(snapshot.lines[1], "h1");
    assert_eq!(snapshot.lines[3], "h3", "the header is truncated at h3");
    assert_eq!(snapshot.lines[4].trim(), "hello", "message row survives");
    assert!(
        snapshot.lines[5].chars().all(|ch| ch == '─' || ch == ' '),
        "border row sits above the composer, got {:?}",
        snapshot.lines[5]
    );
    assert_eq!(
        app.composer_area().1,
        6,
        "the composer keeps its row too, got {:?}",
        snapshot.lines[6]
    );
    assert!(
        snapshot.lines[6].trim().is_empty(),
        "the composer body row is blank: {:?}",
        snapshot.lines[6]
    );
    assert!(snapshot.lines[8].contains("Faux"));
    assert!(
        !snapshot.lines.iter().any(|line| line.contains("h4")),
        "the header tail from h4 on must be dropped: {:?}",
        snapshot.lines
    );
}

#[test]
fn custom_overlay_paints_on_top_of_the_message_view() {
    let mut app = app();
    for i in 0..6 {
        app.messages_mut()
            .push(MessageItem::user(format!("line {i}")));
    }
    // Margin 0 makes the box the full width, so the rows it spans are
    // completely covered and the assertion is unambiguous.
    let handle = app.open_custom(
        Box::new(TextComponent::new(["OVR1", "OVR2"])),
        CustomOptions::overlay().margin(0),
    );
    assert!(app.custom_open());
    assert!(app.custom_visible());

    // height 9, width 24 → message rows 1..=4 (the composer's top rule, body
    // and bottom rule take three rows); the 2-row box is centred on rows 3
    // and 4. The 6 boxed user messages fill 18 transcript rows, so the
    // tail-pinned window starts on block 4's top pad row.
    let snapshot = app.render_snapshot(24, 9);
    assert_eq!(
        snapshot.lines[2].trim(),
        "",
        "third visible row is a box pad row, above the overlay and untouched"
    );
    assert_eq!(snapshot.lines[3], "OVR1", "overlay covers its rows");
    assert_eq!(snapshot.lines[4], "OVR2");
    assert!(
        !snapshot
            .lines
            .iter()
            .any(|line| line.contains("line 4") || line.contains("line 5")),
        "the overlay must cover lines 3 and 4 underneath: {:?}",
        snapshot.lines
    );

    // Hiding the session removes the overlay from the frame without closing
    // it; showing it again brings it back.
    handle.set_visible(false);
    assert!(!app.custom_visible());
    assert_eq!(app.render_snapshot(24, 9).lines[3].trim(), "line 5");
    handle.set_visible(true);
    assert_eq!(app.render_snapshot(24, 9).lines[3], "OVR1");
}

#[test]
fn an_anchored_narrow_overlay_only_covers_its_box() {
    let mut app = app();
    for i in 0..5 {
        app.messages_mut().push(MessageItem::user(format!("m{i}")));
    }
    let _handle = app.open_custom(
        Box::new(TextComponent::new(["OVR1"])),
        CustomOptions::overlay()
            .anchor(OverlayAnchor::TopLeft)
            .width(6),
    );

    // The box is 6 wide, 1 tall, at (1, 1) with the default 1-cell margin.
    // Batch 1.5 spends row 0 on the full-width `─` rule, so the box keeps its
    // absolute (1, 1) and the message rows start at row 1 too: row 0 is the
    // rule, row 1 carries the box, and the rows below it are untouched. The
    // 5 boxed user messages fill 15 transcript rows and the 4-row viewport is
    // tail-pinned, so row 1 is the top pad row of the last visible block.
    let snapshot = app.render_snapshot(24, 9);
    assert_eq!(
        snapshot.lines[0], "────────────────────────",
        "row 0 is the top rule, outside the box"
    );
    // The box covers columns 1..=5 only, so the message row's own first
    // column survives to its left. That column is a box pad row, so it reads
    // as a blank instead of the `m` of an earlier `m1`; either way the point
    // of the test holds — a narrow anchored box must not blank the whole row.
    assert_eq!(
        snapshot.lines[1], " OVR1",
        "box at (1, 1) covers its own columns only: {:?}",
        snapshot.lines[1]
    );
    // The tail-pinned 4-row viewport opens on the two pad rows that precede
    // `m4`, so the last visible message body is row 3.
    assert_eq!(snapshot.lines[2].trim(), "", "row 2 is a pad row");
    assert_eq!(snapshot.lines[3].trim(), "m4", "row 3 is outside the box");
}

#[test]
fn extension_regions_resolve_theme_slots() {
    let mut app = message_app();
    app.set_header(Some(Box::new(TextComponent::styled(
        ["accent header"],
        SpanStyle::fg(ThemeColor::Accent),
    ))));
    let buf = render(&mut app, 24, 5);
    let dark_accent = style_at(&buf, 0, 0).fg;
    assert!(
        dark_accent.is_some(),
        "an extension region must resolve its theme slots"
    );

    // A theme hot-swap reaches the region on the next frame: the region is
    // re-resolved against the live theme rather than cached at set time.
    app.set_theme(builtin_theme("light", ColorMode::TrueColor).expect("light theme"));
    let buf = render(&mut app, 24, 5);
    assert_ne!(style_at(&buf, 0, 0).fg, dark_accent);
}

#[test]
fn editor_text_round_trips_through_the_prompt() {
    let mut app = app();
    app.set_editor_text("draft");
    assert_eq!(app.editor_text(), "draft");
    let snapshot = app.render_snapshot(20, 5);
    assert_eq!(snapshot.prompt_buffer, "draft");
    // The composer has no `> ` label any more (TS parity), so the body row is
    // the draft itself followed by the reverse-video caret marker. Height 5
    // leaves the body between its two `─` rules at row 2.
    assert_eq!(
        snapshot.lines[2], "draft▍",
        "the prompt row renders the buffer plus the cursor: {:?}",
        snapshot.lines[2]
    );
}

#[test]
fn overlay_consumes_input_before_the_prompt() {
    let mut app = app();
    let (probe, _, seen) = Probe::new(["pip"], Some(key('x')));
    let _handle = app.open_custom(Box::new(probe), CustomOptions::overlay());

    // The overlay consumes `x`: the prompt never sees it.
    assert_eq!(app.step_key(key('x')), StepOutcome::Redraw);
    assert_eq!(app.editor_text(), "");
    assert_eq!(seen.lock().expect("lock").len(), 1);

    // The overlay declines `a`, so it falls through the existing layers and
    // reaches the prompt.
    assert_eq!(app.step_key(key('a')), StepOutcome::Redraw);
    assert_eq!(app.editor_text(), "a");
    assert_eq!(seen.lock().expect("lock").len(), 2);
}

#[test]
fn editor_component_gets_keys_before_the_prompt() {
    let mut app = app();
    let (probe, _, seen) = Probe::new(["ed"], Some(key('q')));
    app.set_editor_component(Some(Box::new(probe)));
    assert!(app.has_editor_component());

    assert_eq!(app.step_key(key('q')), StepOutcome::Redraw);
    assert_eq!(app.editor_text(), "", "the component consumed the key");
    assert_eq!(app.step_key(key('b')), StepOutcome::Redraw);
    assert_eq!(
        app.editor_text(),
        "b",
        "unhandled keys still reach the prompt"
    );
    assert_eq!(seen.lock().expect("lock").len(), 2);

    app.clear_editor_component();
    assert!(!app.has_editor_component());
}

#[test]
fn a_non_overlay_custom_replaces_the_editor_and_restores_it() {
    let mut app = app();
    app.set_editor_text("draft");
    let (probe, disposed, _) = Probe::new(["CUSTOM"], None);
    let _handle = app.open_custom(Box::new(probe), CustomOptions::default());

    // The component paints in the editor region instead of the prompt.
    let snapshot = app.render_snapshot(20, 5);
    assert_eq!(snapshot.lines[3].trim(), "CUSTOM");
    assert!(snapshot.lines[4].contains("Faux"));

    assert!(app.close_custom(Some("ok".into())));
    assert_eq!(disposed.load(Ordering::Relaxed), 1);
    let snapshot = app.render_snapshot(20, 5);
    // The prompt returns inside its three-row composer block: status at row 4,
    // bottom rule at 3, body at 2, top rule at 1.
    assert_eq!(
        snapshot.lines[2], "draft▍",
        "the parked prompt comes back: {:?}",
        snapshot.lines[2]
    );
    assert_eq!(
        app.editor_text(),
        "draft",
        "the parked editor text is restored"
    );
}

#[test]
fn replacing_a_widget_disposes_the_old_component_once() {
    let mut app = app();
    let (first, first_disposed, _) = Probe::new(["first"], None);
    app.set_widget("w".into(), Some(Box::new(first)), WidgetPlacement::Above);
    assert_eq!(first_disposed.load(Ordering::Relaxed), 0);

    app.set_widget(
        "w".into(),
        Some(Box::new(TextComponent::new(["second"]))),
        WidgetPlacement::Above,
    );
    assert_eq!(first_disposed.load(Ordering::Relaxed), 1);
    // Batch 1.5 spends row 0 on the full-width `─` rule, so the frame needs one
    // row more than before: at height 7 the composer's three rows plus the
    // status bar leave exactly one row for the Above widget; at height 6 the
    // rule would starve it.
    assert_eq!(line(&app, 20, 8, 2), "second");

    let (third, third_disposed, _) = Probe::new(["third"], None);
    app.set_widget("w".into(), Some(Box::new(third)), WidgetPlacement::Below);
    assert_eq!(third_disposed.load(Ordering::Relaxed), 0);
    app.set_widget("w".into(), None, WidgetPlacement::Below);
    assert_eq!(third_disposed.load(Ordering::Relaxed), 1);
    assert!(app.widget_keys().is_empty());
}

#[test]
fn close_custom_stops_rendering_and_disposes_exactly_once() {
    let mut app = app();
    let (probe, disposed, _) = Probe::new(["OVR"], None);
    let mut handle = app.open_custom(Box::new(probe), CustomOptions::overlay().width(8));

    assert!(app.custom_open());
    // Phase 2 / G3 reserves a row for the editor border; the centred overlay
    // can sit on that row, so the surrounding cells may carry `─` glyphs
    // from the border rather than spaces.
    assert!(
        app.render_snapshot(20, 5).lines[2].contains("OVR"),
        "overlay content visible, got {:?}",
        app.render_snapshot(20, 5).lines[2]
    );

    assert!(app.close_custom(Some("done".into())));
    assert!(!app.custom_open());
    assert!(!app.custom_visible());
    assert_eq!(disposed.load(Ordering::Relaxed), 1);
    assert!(
        !app.render_snapshot(20, 5)
            .lines
            .iter()
            .any(|line| line.contains("OVR")),
        "a closed session must not render"
    );
    assert_eq!(
        handle.try_recv_result(),
        Some(Some("done".to_string())),
        "the handle carries the close result"
    );

    // Closing again is a no-op and never disposes a second time.
    assert!(!app.close_custom(None));
    assert_eq!(disposed.load(Ordering::Relaxed), 1);
}

#[test]
fn opening_a_second_editor_session_cancels_the_first() {
    let mut app = app();
    let (first, disposed, _) = Probe::new(["first"], None);
    let mut first_handle = app.open_custom(Box::new(first), CustomOptions::default());
    let _second = app.open_custom(
        Box::new(TextComponent::new(["second"])),
        CustomOptions::default(),
    );
    assert_eq!(disposed.load(Ordering::Relaxed), 1);
    assert_eq!(first_handle.try_recv_result(), Some(None));
}

#[test]
fn stacked_overlays_paint_in_focus_order_and_report_bounds() {
    let mut app = app();
    let (first, disposed, _) = Probe::new(["AAAAAA"], None);
    let first_handle =
        app.open_custom(Box::new(first), CustomOptions::overlay().margin(0).width(6));
    let second_handle = app.open_custom(
        Box::new(TextComponent::new(["BB"])),
        CustomOptions::overlay().margin(0).width(2),
    );
    assert_eq!(disposed.load(Ordering::Relaxed), 0, "overlays stack");
    assert!(app.custom_is_focused(second_handle.id()));

    // Both centred on the same row: the later (focused) one covers the middle.
    let row = render(&mut app, 20, 5);
    let text: String = (0..20)
        .map(|x| row.cell((x, 2)).expect("cell").symbol().to_string())
        .collect();
    assert!(text.contains("AABBAA"), "second overlay on top: {text:?}");
    assert_eq!(
        second_handle
            .bounds()
            .map(|b| (b.row, b.col, b.width, b.height)),
        Some((2, 9, 2, 1))
    );
    assert_eq!(
        first_handle.bounds().map(|b| (b.width, b.height)),
        Some((6, 1))
    );

    // focus() on the first brings it to the front.
    assert!(app.focus_custom(first_handle.id()));
    assert!(first_handle.is_focused());
    let row = render(&mut app, 20, 5);
    let text: String = (0..20)
        .map(|x| row.cell((x, 2)).expect("cell").symbol().to_string())
        .collect();
    assert!(text.contains("AAAAAA"), "first overlay on top: {text:?}");

    // setHidden(true) drops its bounds.
    assert!(app.set_custom_hidden(first_handle.id(), true));
    assert!(first_handle.bounds().is_none());
    assert!(app.custom_is_focused(second_handle.id()));
}

#[test]
fn per_edge_margin_and_row_col_reach_the_painted_box() {
    let mut app = app();
    let handle = app.open_custom(
        Box::new(TextComponent::new(["BOX"])),
        CustomOptions::overlay()
            .width(3)
            .margin_edges(pi_tui::CustomMargin {
                top: 1,
                right: 0,
                bottom: 0,
                left: 4,
            })
            .anchor(OverlayAnchor::TopLeft),
    );
    render(&mut app, 20, 6);
    let bounds = handle.bounds().expect("painted");
    assert_eq!((bounds.col, bounds.row), (4, 1));
    app.close_custom(None);

    let handle = app.open_custom(
        Box::new(TextComponent::new(["BOX"])),
        CustomOptions::overlay().width(3).margin(0).position(
            Some(pi_tui::OverlayPosition::Abs(2)),
            Some(pi_tui::OverlayPosition::parse_percent("50%").expect("percent")),
        ),
    );
    render(&mut app, 20, 6);
    let bounds = handle.bounds().expect("painted");
    assert_eq!((bounds.col, bounds.row), (8, 2));
}

#[test]
fn key_release_is_delivered_only_to_an_opted_in_overlay() {
    struct Releases {
        seen: Arc<Mutex<Vec<Option<String>>>>,
    }
    impl Component for Releases {
        fn render(&self, _width: u16) -> Vec<pi_tui::styled::StyledLine> {
            TextComponent::new(["R"]).render(10)
        }
        fn handle_input_with_raw(&mut self, _key: Key, raw: Option<&str>) -> bool {
            self.seen
                .lock()
                .expect("lock")
                .push(raw.map(str::to_string));
            true
        }
        fn wants_key_release(&self) -> bool {
            true
        }
    }
    let mut app = app();
    let key = Key::new(KeyCode::Char('a'), KeyModifiers::default());
    assert!(!app.wants_key_release());
    assert!(!app.step_key_release(key, Some("\x1b[97;1:3u")));
    let seen = Arc::new(Mutex::new(Vec::new()));
    app.open_custom(
        Box::new(Releases { seen: seen.clone() }),
        CustomOptions::overlay(),
    );
    assert!(app.wants_key_release());
    assert!(app.step_key_release(key, Some("\x1b[97;1:3u")));
    assert_eq!(
        seen.lock().expect("lock").as_slice(),
        &[Some("\x1b[97;1:3u".to_string())]
    );
}

#[test]
fn full_chrome_order_is_header_message_widgets_prompt_status_footer() {
    let mut app = app();
    app.messages_mut().push(MessageItem::user("hello"));
    app.set_header(Some(Box::new(TextComponent::new(["HEADER"]))));
    app.set_widget(
        "a".into(),
        Some(Box::new(TextComponent::new(["ABOVE"]))),
        WidgetPlacement::Above,
    );
    app.set_widget(
        "b".into(),
        Some(Box::new(TextComponent::new(["BELOW"]))),
        WidgetPlacement::Below,
    );
    app.set_footer(Some(Box::new(TextComponent::new(["FOOTER"]))));

    // Batch 1.5 spends row 0 on the full-width `─` rule, and the boxed user
    // message needs three rows, so the frame needs three rows more than
    // before: height 12, width 30 → rule 1, status 1, the composer block 3
    // (top rule, body, bottom rule), header 1, above 1, message 3, below 1,
    // footer 1. The row order is the whole point: header, above-editor,
    // message, composer body, below-editor, status, footer.
    let snapshot = app.render_snapshot(30, 13);
    assert_eq!(snapshot.lines[1], "HEADER");
    assert_eq!(snapshot.lines[2].trim(), "", "leading widget spacer");
    assert_eq!(snapshot.lines[3], "ABOVE");
    assert_eq!(snapshot.lines[5].trim(), "hello");
    assert_eq!(
        app.composer_area().1,
        8,
        "editor body row: {:?}",
        snapshot.lines[8]
    );
    assert!(
        snapshot.lines[8].trim().is_empty(),
        "the editor body row is blank: {:?}",
        snapshot.lines[8]
    );
    assert_eq!(snapshot.lines[10], "BELOW");
    assert!(
        snapshot.lines[11].contains("Faux"),
        "status row: {:?}",
        snapshot.lines[11]
    );
    assert_eq!(
        snapshot.lines[12], "FOOTER",
        "the footer is the very last row"
    );
}

/// LUM-1412: an extension region narrower than the line it has to paint marks
/// the cut instead of dropping the tail silently.
///
/// The header row is the real case: the driver's startup header is a
/// [`TextComponent`], whose `render` ignores `width`, so on a 44-column
/// terminal the `compactOnboarding` row it carries
/// (`locale::header_folded_line`, longer than the terminal) reached the shared
/// writer intact and used to be clipped mid-word.
#[test]
fn an_overlong_extension_row_is_marked_not_silently_cut() {
    let mut app = message_app();
    app.set_header(Some(Box::new(TextComponent::new([
        "hints hidden on a short terminal — Ctrl+O shows them",
    ]))));

    // Batch 1.5 spends row 0 on the full-width `─` rule, so the header row the
    // test reads moved down by one.
    let snapshot = app.render_snapshot(44, 14);
    assert_eq!(
        snapshot.lines[1], "hints hidden on a short terminal — Ctrl+O…",
        "the header row must say that it is showing a prefix"
    );
    assert_eq!(
        snapshot.lines[1].chars().count(),
        42,
        "a whole word is given up, so the marked row is shorter than the region"
    );

    // Same region one column wider than the row: untouched, no mark.
    app.set_header(Some(Box::new(TextComponent::new(["a row that fits"]))));
    assert_eq!(app.render_snapshot(44, 14).lines[1], "a row that fits");
}

/// The `custom` overlay goes through the same writer, so its rows obey the
/// same rule — the region is a box the overlay author drew, and a silent cut
/// inside it is the same lie.
#[test]
fn an_overlong_overlay_row_is_marked_too() {
    let mut app = message_app();
    // Margin 0 makes the box the full width, so the row under test is exactly
    // the overlay's own line.
    let _handle = app.open_custom(
        Box::new(TextComponent::new([
            "0123456789 abcdefghij klmnopqrst uvwxyz",
        ])),
        CustomOptions::overlay().margin(0),
    );

    let snapshot = app.render_snapshot(24, 10);
    assert_eq!(
        snapshot.lines[4], "0123456789 abcdefghij…",
        "the overlay row drops a whole word and marks it: {:?}",
        snapshot.lines
    );
}
