//! Regular-mode (main-screen) renderer — the port of upstream
//! `packages/tui/src/tui-main-screen.ts`.
//!
//! # Model
//!
//! The terminal's main screen holds two things, top to bottom:
//!
//! 1. **Committed rows** — document rows (startup header + transcript) that
//!    have been written once and are never repainted. As the live area
//!    grows they scroll off the top of the screen into the terminal's own
//!    scrollback, so the shell's scrollbar, search and selection work on the
//!    transcript, and the session stays in the shell after exit.
//! 2. **The live area** — the uncommitted document tail (the streaming
//!    message, a tool still running) followed by the input dock (pending
//!    messages, editor, widgets, status, footer). It is repainted with a
//!    per-row diff against the previous frame, inside a synchronized-output
//!    bracket.
//!
//! The live area holds at most a screen's worth of rows: document rows that
//! no longer fit above the dock are committed (written into the region
//! above the live area, which pushes the oldest screen rows into
//! scrollback). The startup header is committed on the first frame.
//!
//! # Why a custom writer instead of `ratatui::Viewport::Inline`
//!
//! ratatui's inline viewport has a height fixed at construction, while the
//! dock here changes height every few frames (a wrapping composer, the
//! autocomplete list, `/settings`, the tool strip). It also gives no way to
//! detect that already-committed content changed. Upstream's main-screen
//! renderer is a line-diff writer over relative cursor moves; this is the
//! same design, with ratatui still doing the painting into a [`Buffer`]
//! and [`encode_row`] turning buffer rows into the bytes ratatui's crossterm
//! backend would have written.
//!
//! # Redraw rules (upstream parity)
//!
//! A full redraw (`ESC[2J ESC[H ESC[3J`, then every row) happens when:
//! * the terminal was resized (width changes rewrap everything; upstream
//!   also redraws on height changes);
//! * the renderer was invalidated (the tty came back from a child process);
//! * committed rows changed while the session is idle (theme switch,
//!   expanded tool output, `/clear`, a session switch) or the document got
//!   shorter than what is committed — upstream's `firstChanged <
//!   viewportTop` rule. While a turn streams, a changed committed row is
//!   tolerated (left stale) instead of clearing the scrollback every frame;
//! * `terminal.clearOnShrink` is on and the live area shrank without a popup
//!   open (upstream `clearOnShrink`).
//!
//! Only the last two screens of committed rows (and the pinned header) are
//! compared each frame, which keeps the check proportional to the screen
//! rather than to the session length.

use std::fmt::Write as _;
use std::io::{self, Write};

use crossterm::queue;
use crossterm::style::{SetBackgroundColor, SetForegroundColor};
use ratatui::backend::IntoCrossterm;
use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

use crate::terminal::renderer::{find_caret, FrameSource};
use crate::utils::styled::StyledLine;

/// Begin / end synchronized output (DEC mode 2026).
const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";
const SYNC_END: &[u8] = b"\x1b[?2026l";
/// Clear screen, home, clear scrollback — upstream `fullRender(true)`.
const FULL_CLEAR: &[u8] = b"\x1b[2J\x1b[H\x1b[3J";

/// The regular-mode renderer. See the module docs.
#[derive(Debug)]
pub struct InlineRenderer {
    /// Screen row of the hardware cursor; `None` when unknown, which forces
    /// a full redraw to establish a known origin.
    cursor_row: Option<u16>,
    /// Terminal size of the last frame (`(0, 0)` before the first).
    size: (u16, u16),
    /// Document rows already written above the live area.
    committed: Vec<StyledLine>,
    /// Pinned (header) row count of the last frame.
    pinned: usize,
    /// Encoded rows of the live area currently on screen.
    live: Vec<String>,
    /// Screen row of the live area's first row.
    live_top: u16,
    /// Tallest live area since the last full redraw (`clearOnShrink`).
    max_live: usize,
    /// Hardware cursor as last placed: `(row, column, visible)`.
    cursor: Option<(u16, u16, bool)>,
    force_full: bool,
    clear_on_shrink: bool,
    show_hardware_cursor: bool,
    full_redraws: u64,
}

impl InlineRenderer {
    /// A renderer whose cursor sits on screen row `start_row` (where the
    /// shell left it). `None` clears the screen on the first frame.
    pub fn new(start_row: Option<u16>) -> Self {
        Self {
            cursor_row: start_row,
            size: (0, 0),
            committed: Vec::new(),
            pinned: 0,
            live: Vec::new(),
            live_top: start_row.unwrap_or(0),
            max_live: 0,
            cursor: None,
            force_full: false,
            clear_on_shrink: false,
            show_hardware_cursor: false,
            full_redraws: 0,
        }
    }

    /// Repaint everything on the next frame.
    pub fn invalidate(&mut self) {
        self.force_full = true;
    }

    /// `terminal.clearOnShrink`.
    pub fn set_clear_on_shrink(&mut self, enabled: bool) {
        self.clear_on_shrink = enabled;
    }

    /// `showHardwareCursor`.
    pub fn set_show_hardware_cursor(&mut self, enabled: bool) {
        if self.show_hardware_cursor != enabled {
            self.show_hardware_cursor = enabled;
            self.cursor = None;
        }
    }

    /// How many full redraws happened (diagnostics / tests).
    pub fn full_redraws(&self) -> u64 {
        self.full_redraws
    }

    /// Document rows committed so far.
    pub fn committed_rows(&self) -> usize {
        self.committed.len()
    }

    /// Draw one frame of `source` on a `width` × `height` terminal.
    /// Returns whether any row was written.
    pub fn render<W: Write, S: FrameSource + ?Sized>(
        &mut self,
        out: &mut W,
        (width, height): (u16, u16),
        source: &mut S,
    ) -> io::Result<bool> {
        if width == 0 || height == 0 {
            return Ok(false);
        }
        let doc = source.inline_document(width);
        let dock = source.inline_dock(width, height);
        let busy = source.inline_busy();
        let total = doc.lines.len();

        let resized = self.size != (0, 0) && self.size != (width, height);
        let mut full = self.force_full || resized || self.cursor_row.is_none();
        if !full && !self.committed_matches(&doc.lines, doc.pinned, height) {
            full = !busy || total < self.committed.len() || doc.pinned != self.pinned;
        }

        // Geometry: the dock keeps at least one transcript row above it.
        let chrome = dock.chrome.min(height - 1);
        let capacity = usize::from(height - chrome);
        let target = doc.pinned.max(total.saturating_sub(capacity)).min(total);
        let live_height = |committed: usize| -> u16 {
            let rows = total.saturating_sub(target.max(committed));
            let message = rows.max(usize::from(dock.min_message)).clamp(1, capacity);
            chrome + message as u16
        };
        if !full
            && self.clear_on_shrink
            && dock.min_message == 0
            && usize::from(live_height(self.committed.len())) < self.max_live
        {
            full = true;
        }

        let mut frame: Vec<u8> = Vec::new();
        frame.extend_from_slice(SYNC_BEGIN);
        let mut wrote = false;
        if full {
            frame.extend_from_slice(FULL_CLEAR);
            self.cursor_row = Some(0);
            self.committed.clear();
            self.live.clear();
            self.live_top = 0;
            self.max_live = 0;
            self.cursor = None;
            self.force_full = false;
            self.full_redraws += 1;
            wrote = true;
        }
        self.size = (width, height);
        self.pinned = doc.pinned;

        // Commit what no longer fits in the live area. Rows are never
        // un-committed: a document that shrank below the committed count
        // already forced a full redraw above.
        let skip = target.max(self.committed.len()).min(total);
        if skip > self.committed.len() {
            self.commit(&mut frame, source, &doc.lines[..skip], width, height);
            wrote = true;
        }

        // The live area.
        let live_rows = live_height(self.committed.len());
        let area = Rect::new(0, 0, width, live_rows);
        let mut buf = Buffer::empty(area);
        source.render_inline(area, &doc.lines[skip..], &mut buf);
        let next: Vec<String> = (0..live_rows).map(|y| encode_row(&buf, y)).collect();

        // Make room below: scrolling the screen pushes committed rows into
        // scrollback and moves the live area up with them.
        let bottom = usize::from(self.live_top) + usize::from(live_rows);
        if bottom > usize::from(height) {
            let scroll = (bottom - usize::from(height)) as u16;
            self.move_to(&mut frame, height - 1);
            for _ in 0..scroll {
                frame.extend_from_slice(b"\r\n");
            }
            self.live_top = self.live_top.saturating_sub(scroll);
            wrote = true;
        }

        for (index, row) in next.iter().enumerate() {
            if self.live.get(index) == Some(row) {
                continue;
            }
            self.move_to(&mut frame, self.live_top + index as u16);
            frame.extend_from_slice(b"\r\x1b[2K");
            frame.extend_from_slice(row.as_bytes());
            wrote = true;
        }
        if self.live.len() > next.len() {
            // Nothing of ours sits below the live area, so clearing to the end
            // of the screen removes exactly the rows the shrink left behind.
            self.move_to(&mut frame, self.live_top + live_rows);
            frame.extend_from_slice(b"\r\x1b[J");
            wrote = true;
        }
        self.max_live = self.max_live.max(usize::from(live_rows));
        self.live = next;

        // Hardware cursor: parked on the composer caret (where an IME draws
        // its candidate window), visible only with `showHardwareCursor`.
        let caret = find_caret(&buf, source.caret_area());
        let cursor = match caret {
            Some((x, y)) => (self.live_top + y, x, self.show_hardware_cursor),
            None => (self.live_top + live_rows.saturating_sub(1), 0, false),
        };
        if wrote || self.cursor != Some(cursor) {
            self.move_to(&mut frame, cursor.0);
            let _ = write!(
                StringSink(&mut frame),
                "\x1b[{}G{}",
                cursor.1 + 1,
                if cursor.2 { "\x1b[?25h" } else { "\x1b[?25l" }
            );
            self.cursor = Some(cursor);
            frame.extend_from_slice(SYNC_END);
            out.write_all(&frame)?;
            out.flush()?;
        }
        Ok(wrote)
    }

    /// Park the cursor on a fresh line below the live area so whatever
    /// writes next (the shell, an exit message, a child process) starts
    /// after the session instead of on top of it.
    pub fn finish<W: Write>(&mut self, out: &mut W) -> io::Result<()> {
        let mut frame = Vec::new();
        if self.cursor_row.is_some() && !self.live.is_empty() {
            let last = self.live_top + self.live.len() as u16 - 1;
            self.move_to(&mut frame, last);
            frame.extend_from_slice(b"\r\n");
        }
        frame.extend_from_slice(b"\x1b[0m\x1b[?25h");
        out.write_all(&frame)?;
        out.flush()?;
        // Whatever happens next on the terminal is not ours to diff against.
        self.force_full = true;
        self.cursor = None;
        Ok(())
    }

    /// Whether the committed rows still match the document. Checks the
    /// pinned header and the last two screens of committed rows.
    fn committed_matches(&self, lines: &[StyledLine], pinned: usize, height: u16) -> bool {
        let committed = self.committed.len();
        if lines.len() < committed || pinned != self.pinned {
            return false;
        }
        let head = pinned.min(committed);
        if lines[..head] != self.committed[..head] {
            return false;
        }
        let window = committed.saturating_sub(2 * usize::from(height)).max(head);
        lines[window..committed] == self.committed[window..committed]
    }

    /// Write `lines[self.committed.len()..]` where the live area starts and
    /// move the live area below them.
    fn commit<S: FrameSource + ?Sized>(
        &mut self,
        frame: &mut Vec<u8>,
        source: &S,
        lines: &[StyledLine],
        width: u16,
        height: u16,
    ) {
        // The live area is repainted below the new rows, so clear it first.
        self.move_to(frame, self.live_top);
        frame.extend_from_slice(b"\r\x1b[J");
        let mut row = Buffer::empty(Rect::new(0, 0, width, 1));
        for line in &lines[self.committed.len()..] {
            row.reset();
            source.paint_document_row(line, 0, &mut row);
            frame.extend_from_slice(encode_row(&row, 0).as_bytes());
            frame.extend_from_slice(b"\r\n");
            self.newline(height);
            self.committed.push(line.clone());
        }
        self.live_top = self.cursor_row.unwrap_or(0);
        self.live.clear();
    }

    /// Account for a `\r\n`: the cursor moves down, or the screen scrolls
    /// when it is already on the last row.
    fn newline(&mut self, height: u16) {
        let row = self.cursor_row.unwrap_or(0);
        self.cursor_row = Some((row + 1).min(height - 1));
    }

    /// Move the cursor to screen row `row` with relative moves (column is
    /// left alone; callers follow with `\r` or `CSI G`).
    fn move_to(&mut self, frame: &mut Vec<u8>, row: u16) {
        let current = self.cursor_row.unwrap_or(0);
        let mut sink = StringSink(frame);
        if row > current {
            let _ = write!(sink, "\x1b[{}B", row - current);
        } else if row < current {
            let _ = write!(sink, "\x1b[{}A", current - row);
        }
        self.cursor_row = Some(row);
    }
}

/// `fmt::Write` over a byte vector.
struct StringSink<'a>(&'a mut Vec<u8>);

impl std::fmt::Write for StringSink<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

/// Encode row `y` of `buf` as the bytes that paint it from column 0 of a
/// cleared terminal line, ending with an SGR reset.
///
/// Cell selection is ratatui's own diff against an empty row, so wide
/// glyphs, skipped cells (image areas) and forced-width cells (image /
/// hyperlink payloads) are handled exactly as the full-screen path handles
/// them; blank default cells are not written (the line was cleared). Gaps
/// are crossed with `CSI <col> G`, which is absolute within the row.
pub fn encode_row(buf: &Buffer, y: u16) -> String {
    let width = buf.area.width;
    let area = Rect::new(0, 0, width, 1);
    if width == 0 || y >= buf.area.height {
        return String::new();
    }
    let start = usize::from(y) * usize::from(width);
    let mut row = Buffer::empty(area);
    row.content
        .clone_from_slice(&buf.content[start..start + usize::from(width)]);
    let empty = Buffer::empty(area);

    let mut out: Vec<u8> = Vec::new();
    let mut next_col: u16 = 0;
    let mut fg = Color::Reset;
    let mut bg = Color::Reset;
    let mut modifier = Modifier::empty();
    let mut any = false;
    for (x, _, cell) in empty.diff(&row) {
        any = true;
        if x != next_col {
            let _ = write!(StringSink(&mut out), "\x1b[{}G", x + 1);
        }
        if cell.modifier != modifier {
            out.extend_from_slice(b"\x1b[0m");
            fg = Color::Reset;
            bg = Color::Reset;
            push_modifiers(&mut out, cell.modifier);
            modifier = cell.modifier;
        }
        if cell.fg != fg {
            let _ = queue!(out, SetForegroundColor(cell.fg.into_crossterm()));
            fg = cell.fg;
        }
        if cell.bg != bg {
            let _ = queue!(out, SetBackgroundColor(cell.bg.into_crossterm()));
            bg = cell.bg;
        }
        out.extend_from_slice(cell.symbol().as_bytes());
        let columns = match cell.diff_option {
            CellDiffOption::ForcedWidth(width) => width.get(),
            _ => crate::utils::width::columns(cell.symbol()).max(1) as u16,
        };
        next_col = x.saturating_add(columns);
    }
    if any {
        out.extend_from_slice(b"\x1b[0m");
    }
    String::from_utf8(out).unwrap_or_default()
}

fn push_modifiers(out: &mut Vec<u8>, modifier: Modifier) {
    const CODES: [(Modifier, &[u8]); 8] = [
        (Modifier::BOLD, b"\x1b[1m"),
        (Modifier::DIM, b"\x1b[2m"),
        (Modifier::ITALIC, b"\x1b[3m"),
        (Modifier::UNDERLINED, b"\x1b[4m"),
        (Modifier::SLOW_BLINK, b"\x1b[5m"),
        (Modifier::REVERSED, b"\x1b[7m"),
        (Modifier::HIDDEN, b"\x1b[8m"),
        (Modifier::CROSSED_OUT, b"\x1b[9m"),
    ];
    for (flag, code) in CODES {
        if modifier.contains(flag) {
            out.extend_from_slice(code);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::renderer::{InlineDock, InlineDocument};
    use crate::utils::styled::StyledSpan;

    /// A document of plain rows and a fixed one-row dock reading `> `.
    struct Fake {
        lines: Vec<StyledLine>,
        busy: bool,
    }

    fn line(text: &str) -> StyledLine {
        vec![StyledSpan::new(
            text,
            crate::utils::styled::SpanStyle::PLAIN,
        )]
    }

    impl FrameSource for Fake {
        fn render_fullscreen(&mut self, _area: Rect, _buf: &mut Buffer) {}
        fn inline_document(&mut self, _width: u16) -> InlineDocument {
            InlineDocument {
                lines: self.lines.clone(),
                pinned: 0,
            }
        }
        fn inline_dock(&mut self, _width: u16, _height: u16) -> InlineDock {
            InlineDock {
                chrome: 1,
                min_message: 0,
            }
        }
        fn render_inline(&mut self, area: Rect, rows: &[StyledLine], buf: &mut Buffer) {
            let message = area.height - 1;
            for (y, row) in rows.iter().take(usize::from(message)).enumerate() {
                self.paint_document_row(row, y as u16, buf);
            }
            buf.set_string(0, message, "> ", ratatui::style::Style::default());
        }
        fn paint_document_row(&self, line: &StyledLine, y: u16, buf: &mut Buffer) {
            let text = crate::utils::styled::plain_text(line);
            buf.set_string(0, y, text, ratatui::style::Style::default());
        }
        fn inline_busy(&self) -> bool {
            self.busy
        }
        fn caret_area(&self) -> Option<Rect> {
            None
        }
    }

    fn output(renderer: &mut InlineRenderer, fake: &mut Fake, size: (u16, u16)) -> String {
        let mut out = Vec::new();
        renderer.render(&mut out, size, fake).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn encode_row_skips_blank_cells_and_resets() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 1));
        buf.set_string(0, 0, "ab", ratatui::style::Style::default());
        buf.set_string(5, 0, "c", ratatui::style::Style::default());
        assert_eq!(encode_row(&buf, 0), "ab\x1b[6Gc\x1b[0m");
        assert_eq!(encode_row(&Buffer::empty(Rect::new(0, 0, 4, 1)), 0), "");
    }

    #[test]
    fn rows_that_overflow_are_committed_once() {
        let mut fake = Fake {
            lines: (0..3).map(|i| line(&format!("row{i}"))).collect(),
            busy: false,
        };
        let mut renderer = InlineRenderer::new(Some(0));
        let first = output(&mut renderer, &mut fake, (20, 3));
        // Capacity is two document rows above the one-row dock.
        assert_eq!(renderer.committed_rows(), 1);
        assert!(first.contains("row0"));
        // An idle repeat writes nothing at all.
        assert_eq!(output(&mut renderer, &mut fake, (20, 3)), "");
        // A new row commits exactly one more row; row0 is not rewritten.
        fake.lines.push(line("row3"));
        let next = output(&mut renderer, &mut fake, (20, 3));
        assert_eq!(renderer.committed_rows(), 2);
        assert!(!next.contains("row0"));
        assert!(next.contains("row1") && next.contains("row3"));
        assert_eq!(renderer.full_redraws(), 0);
    }

    #[test]
    fn changed_committed_rows_redraw_only_when_idle() {
        let mut fake = Fake {
            lines: (0..4).map(|i| line(&format!("row{i}"))).collect(),
            busy: true,
        };
        let mut renderer = InlineRenderer::new(Some(0));
        output(&mut renderer, &mut fake, (20, 3));
        fake.lines[0] = line("changed");
        output(&mut renderer, &mut fake, (20, 3));
        assert_eq!(renderer.full_redraws(), 0, "tolerated while streaming");
        fake.busy = false;
        let redraw = output(&mut renderer, &mut fake, (20, 3));
        assert_eq!(renderer.full_redraws(), 1);
        assert!(redraw.contains("\x1b[3J") && redraw.contains("changed"));
    }

    #[test]
    fn resize_forces_a_full_redraw() {
        let mut fake = Fake {
            lines: vec![line("a")],
            busy: false,
        };
        let mut renderer = InlineRenderer::new(Some(5));
        output(&mut renderer, &mut fake, (20, 10));
        assert_eq!(renderer.full_redraws(), 0);
        output(&mut renderer, &mut fake, (30, 10));
        assert_eq!(renderer.full_redraws(), 1);
    }
}
