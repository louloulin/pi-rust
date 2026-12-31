//! Presentation knobs and the App's [`FrameSource`] implementation.
//!
//! The App renders the same way for both TUI modes: [`App::render_to_buffer`]
//! paints the chrome regions around a message area. What differs is who
//! fills the message area and what is chrome:
//!
//! * **fullscreen** — the message view paints its scrolled viewport; the
//!   startup header and the top rule are chrome; the scrollbar and the
//!   jump-to-latest pill are drawn.
//! * **regular (inline)** — the startup header and the transcript are one
//!   scrolling document ([`FrameSource::inline_document`]) owned by the
//!   terminal's scrollback; the message area shows only the uncommitted
//!   document rows the renderer hands over, and no screen furniture is drawn.
//!
//! The mode is decided by which [`FrameSource`] entry point the active
//! renderer calls, so the App holds no separate mode flag that could drift
//! from the renderer.

use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;

use super::{message_rect, App};
use crate::components::extension_ui::{ChromeLayout, ExtensionFrame};
use crate::components::message::{working_header_line_with_label, WORKING_LABEL};
use crate::terminal::renderer::{FrameSource, InlineDock, InlineDocument};
use crate::utils::styled::{write_styled_line_hyperlinked, StyledLine};

/// `fullscreenScrollbar`: when the transcript scrollbar is drawn (upstream
/// `ScrollViewScrollbar`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollbarMode {
    /// Only while the transcript overflows the viewport.
    #[default]
    Auto,
    /// Always, reserving its column even when everything fits.
    Always,
    /// Never.
    Hidden,
}

impl ScrollbarMode {
    /// Parse the setting spelling (`auto` / `always` / `hidden`).
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "always" => Some(Self::Always),
            "hidden" => Some(Self::Hidden),
            _ => None,
        }
    }

    /// The setting spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Hidden => "hidden",
        }
    }
}

/// Per-App presentation state.
#[derive(Debug, Default)]
pub(super) struct ScreenState {
    /// `fullscreenScrollbar`.
    scrollbar: ScrollbarMode,
    /// `fullscreenWheelScrollLines`; `None` is `auto` (one line per notch:
    /// the acceleration upstream applies to `auto` is not ported).
    wheel_lines: Option<usize>,
    /// Set while the regular renderer drives the frame.
    inline: Option<InlinePaint>,
}

/// What the regular renderer handed over for the frame being painted.
#[derive(Debug, Default)]
struct InlinePaint {
    /// Uncommitted document rows, painted top-aligned in the message area.
    rows: Vec<StyledLine>,
    /// Measuring popups: paint no document rows at all.
    probe: bool,
}

impl ScreenState {
    /// Whether the frame being painted is a regular-mode live area.
    pub(super) fn is_inline(&self) -> bool {
        self.inline.is_some()
    }

    /// Whether the transcript scrollbar may be drawn / hit-tested.
    pub(super) fn scrollbar_shown(&self) -> bool {
        self.inline.is_none() && self.scrollbar != ScrollbarMode::Hidden
    }

    /// Whether the scrollbar keeps its column while the content fits.
    pub(super) fn scrollbar_always(&self) -> bool {
        self.scrollbar_shown() && self.scrollbar == ScrollbarMode::Always
    }

    /// Lines one wheel notch scrolls the transcript.
    pub(super) fn wheel_lines(&self) -> usize {
        self.wheel_lines.unwrap_or(super::WHEEL_SCROLL_LINES).max(1)
    }
}

impl App {
    /// Apply `fullscreenScrollbar`.
    pub fn set_scrollbar_mode(&mut self, mode: ScrollbarMode) {
        self.screen.scrollbar = mode;
    }

    /// The active `fullscreenScrollbar` mode.
    pub fn scrollbar_mode(&self) -> ScrollbarMode {
        self.screen.scrollbar
    }

    /// Apply `fullscreenWheelScrollLines` (`None` = `auto`). Clamped to
    /// 1..=100 like upstream's settings getter.
    pub fn set_wheel_scroll_lines(&mut self, lines: Option<usize>) {
        self.screen.wheel_lines = lines.map(|lines| lines.clamp(1, 100));
    }

    /// Whether an extension `custom` overlay is on screen. Upstream refuses
    /// a TUI mode switch while one is (`switchTuiMode`).
    pub fn has_custom_overlay(&self) -> bool {
        !self.extension.frame(80).overlays.is_empty()
    }

    /// The rectangle the chrome regions live in: below the top rule in
    /// fullscreen, the whole live area inline (the document above it is
    /// the separation).
    pub(super) fn frame_chrome_area(&self, area: Rect) -> Rect {
        if self.screen.is_inline() {
            area
        } else {
            super::chrome_area(area)
        }
    }

    /// The extension frame for a render: in inline mode the header regions
    /// belong to the document, not to the live area.
    pub(super) fn frame_for_render(&self, width: u16, height: u16) -> ExtensionFrame {
        let mut frame = self.composed_frame(width, height);
        if self.screen.is_inline() {
            frame.prepended_headers.clear();
            frame.header.clear();
        }
        frame
    }

    /// Paint the uncommitted document rows into the message area (inline
    /// mode). Rows past the area are not painted; the renderer sized the
    /// area to hold them.
    pub(super) fn paint_inline_rows(&self, area: Rect, buf: &mut Buffer) {
        let Some(inline) = self.screen.inline.as_ref() else {
            return;
        };
        if inline.probe {
            return;
        }
        for (offset, line) in inline
            .rows
            .iter()
            .take(usize::from(area.height))
            .enumerate()
        {
            write_styled_line_hyperlinked(
                buf,
                area.x,
                area.y + offset as u16,
                area.width,
                line,
                &self.theme,
                self.messages.hyperlinks(),
            );
        }
    }

    /// Plan the live area for `area` and measure how far popups reach into
    /// its message area.
    fn measure_inline_dock(&mut self, area: Rect) -> InlineDock {
        let (frame, layout): (ExtensionFrame, ChromeLayout) = self.plan_frame(area);
        let chrome = area.height.saturating_sub(layout.message);
        // Paint the frame once with an empty transcript: whatever lands in
        // the message area is a popup anchored above the editor (or a
        // floating overlay), and the topmost such row is how much room the
        // live area must keep above the dock.
        if let Some(inline) = self.screen.inline.as_mut() {
            inline.probe = true;
        }
        let mut probe = Buffer::empty(area);
        self.render_to_buffer_impl(
            area,
            &mut probe,
            false,
            self.messages.hyperlinks(),
            &frame,
            &layout,
        );
        if let Some(inline) = self.screen.inline.as_mut() {
            inline.probe = false;
        }
        let message = message_rect(self.frame_chrome_area(area), &layout);
        let bottom = message.y + message.height;
        let top = (message.y..bottom).find(|&y| {
            (message.x..message.x + message.width).any(|x| probe[(x, y)] != Cell::EMPTY)
        });
        InlineDock {
            chrome,
            min_message: top.map_or(0, |top| bottom - top),
        }
    }
}

impl FrameSource for App {
    fn render_fullscreen(&mut self, area: Rect, buf: &mut Buffer) {
        self.screen.inline = None;
        self.render_to_buffer(area, buf);
    }

    fn inline_document(&mut self, width: u16) -> InlineDocument {
        // The header is laid out for an unbounded height: in the document it
        // is never folded to make room for the transcript.
        let frame = self.composed_frame(width, u16::MAX);
        let mut lines = frame.prepended_headers;
        lines.extend(frame.header);
        let pinned = lines.len();
        // The animated "Working" row the message view prepends to a streaming
        // reply is dock material here (upstream keeps its loader in the
        // status container, not in the chat): in the document it would put a
        // changing row above everything the reply commits, and drop out when
        // the reply ends — shifting every committed row of that reply.
        let working = working_header_line_with_label(
            self.messages.spinner_frame(),
            self.messages.working_message().unwrap_or(WORKING_LABEL),
        );
        lines.extend(
            self.messages
                .render_styled_lines_with_links(width, self.messages.hyperlinks())
                .into_iter()
                .filter(|line| *line != working),
        );
        InlineDocument { lines, pinned }
    }

    fn inline_dock(&mut self, width: u16, height: u16) -> InlineDock {
        self.screen.inline.get_or_insert_with(InlinePaint::default);
        self.measure_inline_dock(Rect::new(0, 0, width, height))
    }

    fn render_inline(&mut self, area: Rect, rows: &[StyledLine], buf: &mut Buffer) {
        self.screen.inline = Some(InlinePaint {
            rows: rows.to_vec(),
            probe: false,
        });
        self.render_to_buffer(area, buf);
    }

    fn paint_document_row(&self, line: &StyledLine, y: u16, buf: &mut Buffer) {
        write_styled_line_hyperlinked(
            buf,
            buf.area.x,
            y,
            buf.area.width,
            line,
            &self.theme,
            self.messages.hyperlinks(),
        );
    }

    fn inline_busy(&self) -> bool {
        self.is_busy()
    }

    fn caret_area(&self) -> Option<Rect> {
        let (x, y, width, height) = self.composer_area();
        (width > 0 && height > 0).then(|| Rect::new(x, y, width, height))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollbar_mode_parses_the_setting_values() {
        for mode in [
            ScrollbarMode::Auto,
            ScrollbarMode::Always,
            ScrollbarMode::Hidden,
        ] {
            assert_eq!(ScrollbarMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(ScrollbarMode::parse("sometimes"), None);
    }

    #[test]
    fn inline_mode_hides_the_scrollbar() {
        let mut state = ScreenState::default();
        assert!(state.scrollbar_shown());
        state.inline = Some(InlinePaint::default());
        assert!(!state.scrollbar_shown());
        state.inline = None;
        state.scrollbar = ScrollbarMode::Hidden;
        assert!(!state.scrollbar_shown());
    }
}
