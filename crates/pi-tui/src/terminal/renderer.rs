//! How a rendered frame reaches the terminal.
//!
//! The App always paints into a [`Buffer`]; a [`Renderer`] decides what the
//! terminal sees. Two presentations exist, mirroring upstream's two TUI
//! classes (`packages/tui/src/tui-alt-screen.ts` and `tui-main-screen.ts`,
//! selected by `createInteractiveTui` in
//! `packages/coding-agent/src/modes/interactive/tui-renderer.ts`):
//!
//! | mode | renderer | screen |
//! |---|---|---|
//! | `fullscreen` (default) | [`FullscreenRenderer`] | alternate screen, one terminal-sized buffer, ratatui's cell diff |
//! | `regular` | [`InlineRenderer`] | main screen; finished document rows go to the terminal's scrollback, only the live tail is redrawn |
//!
//! The renderers only need the narrow [`FrameSource`] surface, so they know
//! nothing about the App's state; the App implements the trait.
//!
//! [`enter_screen`] / [`leave_screen`] are the per-mode terminal mode
//! sequences (alternate screen and mouse capture are fullscreen-only:
//! upstream's regular mode leaves selection and scrolling to the terminal).

use std::io::{self, Write};

use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use crossterm::execute;
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::Terminal;

use crate::terminal::inline::InlineRenderer;
use crate::utils::styled::StyledLine;

/// The TUI presentation (`--tui-mode` / the `tuiMode` setting).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScreenMode {
    /// Main-screen rendering: the transcript lives in the terminal's own
    /// scrollback (upstream `TuiMainScreen`).
    Regular,
    /// Alternate-screen rendering with an app-owned scrollable transcript
    /// (upstream `TuiAltScreen`). Upstream's default
    /// (`settings-defaults.ts`: `tuiMode: "fullscreen"`).
    #[default]
    Fullscreen,
}

impl ScreenMode {
    /// Parse the setting / flag spelling.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "regular" => Some(Self::Regular),
            "fullscreen" => Some(Self::Fullscreen),
            _ => None,
        }
    }

    /// The setting / flag spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::Fullscreen => "fullscreen",
        }
    }
}

/// The document an inline frame is built from: the rows that scroll
/// (header + transcript), in order.
#[derive(Debug, Clone, Default)]
pub struct InlineDocument {
    /// Every document row laid out at the frame width.
    pub lines: Vec<StyledLine>,
    /// Leading rows that are never part of the live area (the startup
    /// header). They are committed to scrollback on the first frame.
    pub pinned: usize,
}

/// What the live area needs besides document rows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InlineDock {
    /// Rows of the input dock: pending messages, editor, widgets, status,
    /// footer.
    pub chrome: u16,
    /// Rows a popup (autocomplete, a picker, `/settings`, a dialog) needs
    /// above the dock. The live area grows to at least this many transcript
    /// rows so the popup is not clipped.
    pub min_message: u16,
}

/// What a renderer needs from the thing being drawn. Implemented by the App.
pub trait FrameSource {
    /// Paint a full-screen frame into `buf` (`buf.area == area`).
    fn render_fullscreen(&mut self, area: Rect, buf: &mut Buffer);
    /// The scrolling document laid out at `width`.
    fn inline_document(&mut self, width: u16) -> InlineDocument;
    /// The dock geometry at `width` × `height`.
    fn inline_dock(&mut self, width: u16, height: u16) -> InlineDock;
    /// Paint the live area into `buf`: `rows` (the uncommitted document
    /// tail, top-aligned) followed by the dock.
    fn render_inline(&mut self, area: Rect, rows: &[StyledLine], buf: &mut Buffer);
    /// Paint one document row into row `y` of `buf`, exactly as
    /// [`FrameSource::render_inline`] paints it in the live area.
    fn paint_document_row(&self, line: &StyledLine, y: u16, buf: &mut Buffer);
    /// Whether output is streaming. A committed row that changes while
    /// busy is left alone instead of forcing a full redraw.
    fn inline_busy(&self) -> bool;
    /// The composer's rectangle in the last painted frame, if any. The
    /// hardware cursor goes to the caret glyph inside it.
    fn caret_area(&self) -> Option<Rect>;
}

/// The caret glyph the prompt paints (`render_helpers::paint_prompt`).
const CARET_GLYPH: char = '▍';

/// Find the composer caret in `buf` within `area` (frame coordinates).
pub fn find_caret(buf: &Buffer, area: Option<Rect>) -> Option<(u16, u16)> {
    let area = area?.intersection(buf.area);
    for y in area.y..area.y.saturating_add(area.height) {
        for x in area.x..area.x.saturating_add(area.width) {
            if buf
                .cell((x, y))
                .is_some_and(|cell| cell.symbol().starts_with(CARET_GLYPH))
            {
                return Some((x, y));
            }
        }
    }
    None
}

/// Alternate-screen renderer: the App paints a terminal-sized buffer and
/// ratatui's cell diff writes only what changed.
#[derive(Debug, Default)]
pub struct FullscreenRenderer {
    /// The frame on screen, so an idle tick that renders the same cells
    /// writes nothing at all (`docs/parity/tui-idle-traffic.json`).
    painted: Option<Buffer>,
    /// Clear the screen and drop ratatui's back buffer before the next
    /// frame (after a suspend, or a switch from the regular renderer).
    needs_clear: bool,
    show_hardware_cursor: bool,
}

impl FullscreenRenderer {
    fn render<W: Write, S: FrameSource + ?Sized>(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<W>>,
        source: &mut S,
    ) -> io::Result<bool> {
        if self.needs_clear {
            // `Terminal::clear` would ask the terminal for the cursor (a
            // `CSI 6n` round trip on the tty the input reader owns); clearing
            // the backend and emptying the diff baseline is all a full repaint
            // needs.
            ratatui::backend::Backend::clear(terminal.backend_mut())?;
            terminal.swap_buffers();
            self.painted = None;
            self.needs_clear = false;
        }
        let size = terminal.size()?;
        let area = Rect::new(0, 0, size.width, size.height);
        let mut next = Buffer::empty(area);
        source.render_fullscreen(area, &mut next);
        if self.painted.as_ref() == Some(&next) {
            return Ok(false);
        }
        let cursor = if self.show_hardware_cursor {
            find_caret(&next, source.caret_area())
        } else {
            None
        };
        terminal.draw(|frame| {
            let target = frame.buffer_mut();
            if target.area == next.area {
                target.content.clone_from_slice(&next.content);
            } else {
                // `Terminal::size()` and the frame ratatui hands the closure
                // disagreed (a resize landing between the two calls).
                *target = next.clone();
            }
            if let Some(position) = cursor {
                frame.set_cursor_position(position);
            }
        })?;
        self.painted = Some(next);
        Ok(true)
    }
}

/// The active presentation.
#[derive(Debug)]
pub enum Renderer {
    /// Alternate screen.
    Fullscreen(FullscreenRenderer),
    /// Main screen + scrollback.
    Inline(InlineRenderer),
}

impl Renderer {
    /// A renderer for `mode`. `start_row` is the cursor's screen row when
    /// the regular renderer takes over (`None` when unknown: the first frame
    /// then clears the screen to establish a known origin).
    pub fn new(mode: ScreenMode, start_row: Option<u16>) -> Self {
        match mode {
            ScreenMode::Fullscreen => Self::Fullscreen(FullscreenRenderer::default()),
            ScreenMode::Regular => Self::Inline(InlineRenderer::new(start_row)),
        }
    }

    /// Which presentation this is.
    pub fn mode(&self) -> ScreenMode {
        match self {
            Self::Fullscreen(_) => ScreenMode::Fullscreen,
            Self::Inline(_) => ScreenMode::Regular,
        }
    }

    /// Draw one frame. Returns whether anything was written.
    pub fn render<W: Write, S: FrameSource + ?Sized>(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<W>>,
        source: &mut S,
    ) -> io::Result<bool> {
        match self {
            Self::Fullscreen(renderer) => renderer.render(terminal, source),
            Self::Inline(renderer) => {
                let size = terminal.size()?;
                renderer.render(terminal.backend_mut(), (size.width, size.height), source)
            }
        }
    }

    /// Forget what is on screen: the next frame repaints from scratch
    /// (after the tty was handed to a child process).
    pub fn invalidate(&mut self) {
        match self {
            Self::Fullscreen(renderer) => renderer.needs_clear = true,
            Self::Inline(renderer) => renderer.invalidate(),
        }
    }

    /// Leave the terminal ready for someone else to write: the regular
    /// renderer parks the cursor below its content so the shell (or a
    /// child process) continues after it. A no-op for fullscreen, whose
    /// screen is discarded with the alternate buffer.
    pub fn finish<W: Write>(&mut self, out: &mut W) -> io::Result<()> {
        match self {
            Self::Fullscreen(_) => Ok(()),
            Self::Inline(renderer) => renderer.finish(out),
        }
    }

    /// `showHardwareCursor`: show the terminal cursor at the composer caret.
    pub fn set_show_hardware_cursor(&mut self, enabled: bool) {
        match self {
            Self::Fullscreen(renderer) => {
                if renderer.show_hardware_cursor != enabled {
                    renderer.show_hardware_cursor = enabled;
                    renderer.painted = None;
                }
            }
            Self::Inline(renderer) => renderer.set_show_hardware_cursor(enabled),
        }
    }

    /// `terminal.clearOnShrink`: a regular-mode live area that shrinks
    /// triggers a full redraw instead of leaving blank rows (upstream
    /// `TuiMainScreen` only).
    pub fn set_clear_on_shrink(&mut self, enabled: bool) {
        if let Self::Inline(renderer) = self {
            renderer.set_clear_on_shrink(enabled);
        }
    }
}

/// Switch the terminal into `mode`'s screen state (raw mode is the
/// caller's): fullscreen enters the alternate screen and captures the mouse,
/// regular stays on the main screen with the terminal owning selection and
/// the wheel. Bracketed paste is on in both.
pub fn enter_screen<W: Write>(out: &mut W, mode: ScreenMode) -> io::Result<()> {
    match mode {
        ScreenMode::Fullscreen => execute!(
            out,
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        ),
        ScreenMode::Regular => execute!(out, EnableBracketedPaste, crossterm::cursor::Hide),
    }
}

/// Undo [`enter_screen`].
pub fn leave_screen<W: Write>(out: &mut W, mode: ScreenMode) -> io::Result<()> {
    match mode {
        ScreenMode::Fullscreen => execute!(
            out,
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen
        ),
        ScreenMode::Regular => execute!(out, DisableBracketedPaste, crossterm::cursor::Show),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_mode_round_trips_and_defaults_to_fullscreen() {
        assert_eq!(ScreenMode::default(), ScreenMode::Fullscreen);
        for mode in [ScreenMode::Regular, ScreenMode::Fullscreen] {
            assert_eq!(ScreenMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(ScreenMode::parse("fancy"), None);
    }

    #[test]
    fn find_caret_scans_only_the_composer_area() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 3));
        buf[(2, 0)].set_symbol("▍");
        buf[(4, 2)].set_symbol("▍");
        assert_eq!(find_caret(&buf, Some(Rect::new(0, 2, 10, 1))), Some((4, 2)));
        assert_eq!(find_caret(&buf, None), None);
    }
}
