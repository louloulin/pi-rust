//! Integration coverage for the App's themed buffer pipeline.
//!
//! Unlike `tests/styles.rs` (which asserts on the `*_themed` ANSI strings),
//! these tests drive the real interactive render path — `App::render_to_buffer`
//! — and assert the [`ratatui::style::Style`] carried by the rendered cells.
//! They also cover the theme hot-swap requirement: replacing the App's theme
//! must be reflected by the very next render.

use std::sync::Arc;

use pi_agent_core::{Agent, AgentOptions, ThinkingLevel};
use pi_ai::providers::faux::FauxProvider;
use pi_protocol::{Api, Model, ProviderId};
use pi_tui::app::{App, AppConfig};
use pi_tui::autocomplete::{CombinedAutocompleteProvider, SlashCommand};
use pi_tui::input::Key;
use pi_tui::theme::{builtin_theme, ColorMode};
use pi_tui::{MessageItem, Selector, SelectorItem};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

/// Dark palette values (`assets/themes/dark.json`).
const ACCENT: Color = Color::Rgb(167, 152, 215);
const MUTED: Color = Color::Rgb(157, 165, 169);
const TEXT: Color = Color::Rgb(222, 224, 225);
const BORDER_MUTED: Color = Color::Rgb(118, 129, 134);
const SELECTED_BG: Color = Color::Rgb(33, 59, 73);

/// Dark palette `bashMode` (`vars.green` in `assets/themes/dark.json`).
const BASH_MODE: Color = Color::Rgb(94, 178, 134);

/// Dark palette thinking-border slots (`assets/themes/dark.json`).
const THINKING_HIGH: Color = Color::Rgb(151, 118, 229);
const THINKING_MAX: Color = Color::Rgb(254, 84, 98);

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
        session_id: "test".into(),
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

/// A cell that was never themed keeps `ratatui`'s `Color::Reset` default and
/// no modifiers.
fn is_unstyled(style: Style) -> bool {
    style.fg == Some(Color::Reset)
        && style.bg == Some(Color::Reset)
        && style.add_modifier.is_empty()
}

fn symbol_at(buf: &Buffer, x: u16, y: u16) -> String {
    buf.cell((x, y))
        .expect("cell in bounds")
        .symbol()
        .to_string()
}

/// The text of one rendered row, used to assert on the status bar's
/// composed content rather than on individual cells.
fn row_text(buf: &Buffer, y: u16, width: u16) -> String {
    (0..width)
        .filter_map(|x| buf.cell((x, y)))
        .map(|cell| cell.symbol())
        .collect()
}

/// One rendered row as a quoted `String`, for inclusion in assertion
/// failure messages.
fn rows_text(buf: &Buffer, y: u16) -> String {
    let width = buf.area().width;
    row_text(buf, y, width)
}

#[test]
fn app_buffer_cells_carry_the_theme_colours() {
    let mut app = app();
    app.messages_mut().push(MessageItem::user("hello"));
    app.messages_mut().push(MessageItem::assistant("hi"));
    // Phase 2 / G3 reserves chrome rows for the editor's rules above *and*
    // below the body. Batch 1.5 adds a full-width top `─` rule at row 0,
    // which pushes every content row down by one, and the user message is
    // boxed (upstream's `Box(paddingX, 1, bgFn)`) so its one-line body takes
    // three rows. Height 9 therefore keeps both messages in view *and*
    // leaves the status bar its own row.
    let buf = render(&mut app, 40, 9);

    // Batch 1.5 shifts every content row down by one and the box padding
    // shifts the assistant down by three more: row 0 is the top `─` rule,
    // rows 1..=3 are the user block (pad, `hello`, pad), row 4 carries the
    // assistant, the composer's top rule lives at row 5, the editor body at
    // row 6, the bottom rule at row 7, and the status bar at row 8.
    // Message rows: `hello` (row 2) and `  hi` (row 4). P9 removed the
    // `> ` prefix from user messages — `userMessageText` now owns the
    // first column, and the body takes the `text` colour from the theme.
    assert_eq!(symbol_at(&buf, 0, 2), "h");
    assert_eq!(style_at(&buf, 0, 2).fg, Some(TEXT));
    // The assistant body renders as markdown by default (`AppConfig::markdown`),
    // and a markdown paragraph carries no theme slot — upstream's `Markdown`
    // inherits the terminal's default text style — so those cells stay
    // unstyled. The assistant still keeps its two-cell indent.
    assert_eq!(symbol_at(&buf, 0, 4), " ");
    assert_eq!(symbol_at(&buf, 2, 4), "h");
    assert!(is_unstyled(style_at(&buf, 2, 4)));

    // The editor body sits at row 6, bracketed by the two rule rows
    // (Phase 2 / G3): the top rule at row 5 and the bottom rule at row 7
    // — `─` glyphs in the same border colour. The rules only paint when
    // the composer is multi-row; at height 9 with two short messages the
    // composer has the room to wrap, so they are visible.
    assert_eq!(symbol_at(&buf, 0, 5), "─");
    assert_eq!(symbol_at(&buf, 0, 7), "─");
    assert_eq!(style_at(&buf, 2, 6).bg, Some(SELECTED_BG));
}

#[test]
fn set_theme_hot_swaps_the_next_render() {
    let mut app = app();
    app.messages_mut().push(MessageItem::user("hello"));

    // Batch 1.5: row 0 is the top `─` rule, and the boxed user message puts
    // its one-line body on the middle of three rows, so the body lives at
    // row 2 of the 8-row frame (rule 1, message 3, composer 3, status 1).
    let dark = render(&mut app, 40, 8);
    assert_eq!(style_at(&dark, 0, 2).fg, Some(TEXT));

    app.set_theme(builtin_theme("light", ColorMode::TrueColor).expect("light theme"));
    let light = render(&mut app, 40, 8);
    assert_eq!(style_at(&light, 0, 2).fg, Some(Color::Rgb(59, 63, 65)));
    // The visible text is unchanged by the palette.
    assert_eq!(symbol_at(&light, 0, 2), "h");
    assert_eq!(symbol_at(&light, 1, 2), "e");

    // Switching back restores the dark text colour on the same App instance.
    app.set_theme_by_name("dark").expect("built-in dark");
    let back = render(&mut app, 40, 8);
    assert_eq!(style_at(&back, 0, 2).fg, Some(TEXT));
}

#[test]
fn bash_mode_colours_the_prompt_label() {
    let mut app = app();
    // The editor body is bracketed by the composer's two rule rows; at
    // height 6 the frame is row 0 (Batch 1.5 screen-top rule), row 1
    // (empty message area), row 2 (composer top rule), row 3 (the body)
    // and row 4 (composer bottom rule), with the status bar on row 5.
    // The prompt label occupies the first cell of the body row.
    app.set_editor_text("!ls");
    let buf = render(&mut app, 40, 6);
    // P9 removed the `> ` chevron prefix; the bash-mode signal now lives
    // on the leading `!`/`!!` indicator. The composer paints that indicator
    // in `BashMode` so the user can still tell the buffer is a shell
    // submission rather than a model prompt.
    assert_eq!(symbol_at(&buf, 0, 3), "!");
    assert_eq!(style_at(&buf, 0, 3).fg, Some(BASH_MODE));
    // Only the indicator carries bash-mode colour; the rest of the row
    // keeps its default body colour and the `selectedBg` slot the composer
    // paints on every row.
    assert_eq!(symbol_at(&buf, 1, 3), "l");
    assert_ne!(style_at(&buf, 1, 3).fg, Some(BASH_MODE));
    assert_eq!(style_at(&buf, 2, 3).bg, Some(SELECTED_BG));

    // A normal buffer paints nothing in the bash-mode colour — the body
    // just inherits the default body colour.
    app.set_editor_text("ls");
    let buf = render(&mut app, 40, 6);
    assert_ne!(style_at(&buf, 0, 3).fg, Some(BASH_MODE));
}

#[test]
fn the_prompt_label_follows_the_thinking_level() {
    // P9 removed the `> ` chevron label that used to take the thinking-level
    // border colour on the composer's first row. The thinking level still
    // drives the border row painted above a multi-row composer (the
    // `─` separator from Phase 2 / G3), so we exercise that path here by
    // filling the buffer with enough newlines to force `max_rows > 1`.
    let mut app = app();

    app.set_thinking_level(ThinkingLevel::High);
    app.set_editor_text("alpha\nbeta\ngamma\ndelta\nepsilon\nzeta");
    let buf = render(&mut app, 40, 6);
    // Border row sits immediately above the composer's rectangle. With
    // height=6 the layout reserves row 5 for the status bar and one
    // message row at the top, leaving 4 rows for the editor — the two rule
    // rows plus two composer rows. Batch 1.5 adds the screen-top rule at
    // row 0, so the composer's top rule now lives at y = 2 (was 1).
    assert_eq!(style_at(&buf, 0, 2).fg, Some(THINKING_HIGH));

    app.set_thinking_level(ThinkingLevel::Max);
    let buf = render(&mut app, 40, 6);
    assert_eq!(style_at(&buf, 0, 2).fg, Some(THINKING_MAX));

    // Bash mode still wins over the thinking colour on the border row.
    app.set_editor_text("!ls\nalpha\nbeta\ngamma\ndelta\nepsilon");
    let buf = render(&mut app, 40, 6);
    assert_eq!(style_at(&buf, 0, 2).fg, Some(BASH_MODE));
}

#[test]
fn the_status_bar_shows_the_level_only_for_reasoning_models() {
    let mut app = app();

    // The status bar is the last row of the frame: `chrome_area` spends row 0
    // on the Batch 1.5 rule and budgets the rest of the chrome against
    // `height - 1`, so the bar still lands on row `height - 1` at h=4.
    app.set_thinking_supported(true);
    app.set_thinking_level(ThinkingLevel::Off);
    let buf = render(&mut app, 60, 4);
    let status = row_text(&buf, 3, 60);
    assert!(status.contains("• thinking off"), "got {status:?}");

    app.set_thinking_level(ThinkingLevel::High);
    let buf = render(&mut app, 60, 4);
    let status = row_text(&buf, 3, 60);
    assert!(status.contains("• high"), "got {status:?}");

    // Upstream's footer only shows the segment for reasoning models.
    app.set_thinking_supported(false);
    app.set_thinking_level(ThinkingLevel::Medium);
    let buf = render(&mut app, 60, 4);
    let status = row_text(&buf, 3, 60);
    assert!(!status.contains('•'), "got {status:?}");
}

#[test]
fn a_plain_theme_renders_unstyled_cells() {
    let mut app = app();
    app.messages_mut().push(MessageItem::user("hello"));
    app.set_theme(builtin_theme("dark", ColorMode::None).expect("plain theme"));
    let buf = render(&mut app, 40, 8);

    // P9 removed the `> ` prefix from user messages — the user body now
    // starts at column 0 and inherits the default text colour. Batch 1.5
    // adds a full-width top rule at row 0, and the user message is boxed
    // (upstream's `Box(paddingX, 1, bgFn)`), so the body sits on the middle
    // of three rows: row 2 of the 8-row frame.
    assert_eq!(symbol_at(&buf, 0, 2), "h");
    assert!(is_unstyled(style_at(&buf, 0, 2)));
    assert!(is_unstyled(style_at(&buf, 1, 2)));
    assert!(is_unstyled(style_at(&buf, 0, 3)));
}

#[test]
fn selector_overlay_uses_the_title_border_and_selected_row_slots() {
    let mut app = app();
    let items = vec![
        SelectorItem::new("alpha", "Alpha").with_description("one"),
        SelectorItem::new("beta", "Beta").with_description("two"),
    ];
    app.open_selector(Selector::new("Pick", items));
    let buf = render(&mut app, 60, 12);

    // The picker stands in for the composer (upstream swaps it into
    // `editorContainer`), so its rows are found from the rectangle the paint
    // recorded rather than from a fixed offset: title, its `─` rule, then the
    // two items.
    let (_, first, _, _) = app.selector_area();
    let title = style_at(&buf, 0, first);
    assert_eq!(symbol_at(&buf, 0, first), "P");
    assert_eq!(title.fg, Some(ACCENT));
    assert!(title.add_modifier.contains(Modifier::BOLD));

    assert_eq!(symbol_at(&buf, 0, first + 1), "─");
    assert_eq!(style_at(&buf, 0, first + 1).fg, Some(BORDER_MUTED));

    // The first item row is the selected one: accent fg over the selectedBg.
    let selected = style_at(&buf, 0, first + 2);
    assert_eq!(symbol_at(&buf, 0, first + 2), "→");
    assert_eq!(selected.fg, Some(ACCENT));
    assert_eq!(selected.bg, Some(SELECTED_BG));

    // The non-selected item's description column is muted. N7
    // right-aligns descriptions to the row's right edge (column 59 for
    // width=60), so the description "two" sits flush at columns 57–59.
    assert!(is_unstyled(style_at(&buf, 2, first + 3)));
    assert_eq!(style_at(&buf, 57, first + 3).fg, Some(MUTED));
    assert_eq!(symbol_at(&buf, 57, first + 3), "t"); // "two" ends at column 59
}

#[test]
fn the_composer_dropdown_paints_the_select_list_theme_roles() {
    // LUM-1305: the dropdown is laid out by the shared `SelectList`
    // implementation, so its cells carry the same roles the modal pickers
    // do — `accent` over `selectedBg` for the highlighted row, `muted` for
    // the description column, and an unstyled label. The App used to derive
    // the style from the row text itself and painted every candidate row
    // `muted`, so a label and its description came out the same colour.
    let mut app = app();
    app.prompt_mut()
        .editor_mut()
        .set_autocomplete_provider(Arc::new(CombinedAutocompleteProvider::new(
            vec![
                SlashCommand::new("help").with_description("show this help text"),
                SlashCommand::new("clear").with_description("wipe the message view"),
            ],
            std::env::temp_dir(),
        )));
    app.step_key(Key::char('/'));
    let buf = render(&mut app, 80, 12);

    let selected_row = row_containing(&buf, 80, 12, "→ help");
    let plain_row = row_containing(&buf, 80, 12, "  clear");
    assert_eq!(plain_row, selected_row + 1, "the list is one row per item");

    // N7 right-aligns the description column. With width=80:
    //  - "show this help text" (19 cols) is right-aligned → columns 61–79
    //  - "wipe the message view" (21 cols) is right-aligned → columns 59–79
    let selected_desc_start: u16 = (80 - "show this help text".chars().count()) as u16;
    let plain_desc_start: u16 = (80 - "wipe the message view".chars().count()) as u16;
    assert_eq!(
        symbol_at(&buf, selected_desc_start, selected_row),
        "s",
        "selected row {selected_row} col {selected_desc_start}: row was {:?}",
        rows_text(&buf, selected_row)
    );
    assert_eq!(
        symbol_at(&buf, plain_desc_start, plain_row),
        "w",
        "plain row {plain_row} col {plain_desc_start}: row was {:?}",
        rows_text(&buf, plain_row)
    );

    // The selected row is wrapped whole: accent fg over selectedBg, label and
    // description alike.
    let selected_label = style_at(&buf, 2, selected_row);
    assert_eq!(selected_label.fg, Some(ACCENT));
    assert_eq!(selected_label.bg, Some(SELECTED_BG));
    let selected_description = style_at(&buf, selected_desc_start, selected_row);
    assert_eq!(selected_description.fg, Some(ACCENT));
    assert_eq!(selected_description.bg, Some(SELECTED_BG));

    // A plain row keeps its label at the terminal default and only the
    // description column takes `muted`.
    assert!(is_unstyled(style_at(&buf, 2, plain_row)));
    assert_eq!(style_at(&buf, plain_desc_start, plain_row).fg, Some(MUTED));
    // The right-aligned description ends flush with the row's right edge:
    // "wipe the message view" (21 cols) is right-aligned into columns
    // 59..=79, so the trailing "w" lives in the last column.
    assert_eq!(symbol_at(&buf, 79, plain_row), "w");
}

/// The `y` of the first row whose text contains `needle`.
fn row_containing(buf: &Buffer, width: u16, height: u16, needle: &str) -> u16 {
    (0..height)
        .find(|y| row_text(buf, *y, width).contains(needle))
        .unwrap_or_else(|| panic!("no row contains {needle:?}"))
}

#[test]
fn hot_reload_picks_up_an_edited_custom_theme_file() {
    // Hot-reload is opt-in. The watcher only arms when the active
    // theme resolves to a file on disk — built-ins are read-only by
    // design — so we drop a custom theme into a temp dir, install it
    // on the App, then enable hot-reload. Editing the file should
    // flip a colour the buffer uses for `userMessageText` on the next
    // poll.
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "pi-tui-app-theme-hot-reload-{}-{}",
        std::process::id(),
        n,
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");

    // `dark.json` shipped by the workspace is what `Theme::source_path`
    // will resolve to once we install it. We copy it into the temp
    // dir, tweak the userText colour, and load via load_theme_from_path
    // so source_path points at our temp copy.
    let dark_assets = workspace_path("assets/themes/dark.json");
    let custom_path = dir.join("dark.json");
    std::fs::copy(&dark_assets, &custom_path).expect("copy dark.json fixture");

    let mut app = app();
    app.messages_mut().push(MessageItem::user("hello"));
    let initial =
        pi_tui::theme::load_theme_from_path(&custom_path, pi_tui::theme::ColorMode::TrueColor)
            .expect("custom dark theme loads");
    app.set_theme(initial);
    assert!(
        !app.theme_hot_reload_active(),
        "hot-reload is off by default"
    );

    // Flip the config on. `set_theme` re-arms the watcher only when
    // hot-reload is already on, so we call the setter after the
    // theme was installed — the controller then arms itself against
    // the file we just loaded.
    app.set_theme_hot_reload(true);
    assert!(
        app.theme_hot_reload_active(),
        "watcher is armed on the custom file"
    );

    // Editing the file: bump the userText slot so the buffer paints
    // a brand new colour. The poll is forced by mutating the file's
    // mtime — sleep + write beats the second-resolution timestamp
    // granularity on most filesystems.
    let mut bytes = std::fs::read(&custom_path).expect("read custom theme");
    // Replace the `text` hex with a saturated red that no built-in
    // theme uses, so any cell that previously read `TEXT` now reads
    // RED. The dark theme's `vars.text` is the only `"text"` var
    // by convention, so a literal substring match is enough.
    let needle = b"\"text\": \"okhsl(234 3% 89%)\"";
    let pos = bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("text slot in fixture");
    bytes.splice(
        pos..pos + needle.len(),
        Vec::from(&b"\"text\": \"#ff0000\""[..]),
    );
    std::thread::sleep(std::time::Duration::from_millis(50));
    std::fs::write(&custom_path, &bytes).expect("rewrite custom theme");

    // Drive the watcher. App::poll_theme_changes is what the render
    // loop calls on its idle beat.
    assert!(app.poll_theme_changes(), "poll reports the edit");

    // Verify the theme was actually reloaded by reading the resolved
    // slot directly. The buffer-cell assertion in the existing theme
    // tests is brittle to layout shifts; here we just want to know
    // that the watcher fired and the JSON was re-parsed, so the
    // resolved fg value for `text` (which `userMessageText` aliases)
    // is now red.
    let theme = app.theme();
    let red = match theme.fg_value(pi_tui::theme::ThemeColor::Text) {
        Some(pi_tui::theme::ColorValue::Hex(hex)) => {
            assert_eq!(hex, "#ff0000", "text slot flipped to red");
            Some(hex.clone())
        }
        other => panic!("text slot did not resolve to a hex: {other:?}"),
    };
    let _ = red;

    // Render after the reload and check that at least one cell paints
    // the new colour. We scan the whole buffer because the layout-
    // specific row/column indexes shift as messages and chrome
    // change; the palette is global so a single red cell somewhere
    // is sufficient evidence the watcher drove the theme swap.
    let buf = render(&mut app, 40, 9);
    let mut found_red = false;
    for y in 0..buf.area().height {
        for x in 0..buf.area().width {
            if let Some(cell) = buf.cell((x, y)) {
                if cell.style().fg == Some(Color::Rgb(255, 0, 0)) {
                    found_red = true;
                    break;
                }
            }
        }
        if found_red {
            break;
        }
    }
    assert!(
        found_red,
        "at least one rendered cell should now carry the red colour"
    );

    // A second poll with no further edits is a no-op.
    assert!(
        !app.poll_theme_changes(),
        "post-edit poll stays idle until another edit lands"
    );
}

/// Walk the repo to find `assets/themes/dark.json` regardless of
/// where `cargo test` is run from. Falls back to the source tree
/// the workspace uses at build time.
fn workspace_path(relative: &str) -> std::path::PathBuf {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .join("assets")
        .join("themes")
        .join("dark.json")
        .canonicalize()
        .unwrap_or_else(|_| manifest_dir.join(relative))
}

#[test]
fn selector_ansi_strings_match_the_styled_buffer_text() {
    // The span-based buffer path and the legacy ANSI path must agree on the
    // visible layout, so a caller migrating between them sees no jump.
    let mut app = app();
    app.open_selector(Selector::new(
        "Pick",
        vec![SelectorItem::new("alpha", "Alpha").with_description("one")],
    ));
    let snapshot = app.render_snapshot(60, 12);
    let buf = render(&mut app, 60, 12);

    // The picker is bottom-anchored to the composer, so its title row comes
    // from the rectangle the paint recorded; the two render paths must agree
    // on it as much as on the text.
    let (_, first, _, _) = app.selector_area();
    let title_row: String = (0..60)
        .map(|x| symbol_at(&buf, x, first))
        .collect::<String>()
        .trim_end()
        .to_string();
    assert_eq!(title_row, "Pick");
    assert_eq!(snapshot.lines[first as usize], "Pick");
}
