//! `TextAreaBridge` — Phase 18 / P18.3 adapter for the multi-line composer.
//!
//! Wraps `ratatui_textarea::TextArea<'static>` and exposes the small
//! surface area pi-tui needs:
//!
//! - per-frame style + cursor style (Martty `src/ui.rs:3180-3187`)
//! - direct render into a `ratatui::Frame` via `Frame::render_widget(&*ta, area)`
//!   (no `Block` wrap — Martty `src/ui.rs:3187`)
//! - text accessors used by `App::editor_text` / `editor_set_text` and
//!   by the `Submit` handler that hands the typed message to the agent loop
//!
//! `handle_key(KeyEvent)` and `dispatch(TextAreaAction)` route through
//! a `classify` table so P18.4's `Composer` can implement a pure
//! action-driven keymap (Martty `src/app.rs:6273-6330`,
//! `src/input/keymap.rs:13-85`).
//!
//! `paste_burst` (`crates/pi-tui/src/components/paste_burst.rs`) is held
//! here so that when the burst classifier flags a pasted chunk, we
//! insert it as one block rather than char-by-char. Without this hook
//! the widget's per-character mode breaks large paste fidelity.

use std::time::Instant;

use crossterm::event::{KeyEvent, KeyEventKind};
use ratatui::style::Style;
use ratatui::widgets::Block;

use ratatui_textarea::{CursorMove, Input, Scrolling, TextArea, WrapMode};

use crate::core::input_parse::PasteBurst;
use crate::theme::Theme;

use super::textarea_action::{classify as classify_action, TextAreaAction};

/// Where the textarea renders: with or without a surrounding block.
///
/// Martty renders with **no** block (`src/ui.rs:3187` — the composer
/// chrome is drawn by the caller). We default to `Bare` and only accept
/// a `With` block when an outer `Block` (e.g. the modal-style composer
/// used in `dialog`) explicitly asks for one.
#[derive(Debug, Clone, Default)]
#[allow(clippy::large_enum_variant)]
pub enum Chrome<'a> {
    /// No surrounding block — Martty's pattern.
    #[default]
    Bare,
    /// A caller-supplied block (modal wrapper, focus state, etc.).
    With(Block<'a>),
}

/// Adapter over `ratatui_textarea::TextArea<'static>`.
///
/// Constructed via [`TextAreaBridge::new`]. The `paste_burst` classifier
/// is internal; callers do not need to interact with it.
#[derive(Debug, Clone)]
pub struct TextAreaBridge {
    inner: TextArea<'static>,
    paste_burst: PasteBurst,
    wrap: WrapMode,
}

impl TextAreaBridge {
    /// Build a single-line composer with `prompt_label` as the first-line
    /// prefix (left as future work — TS pi-tui draws its own prompt glyph;
    /// P18.4 will wire `Composer` to attach that glyph on the left margin
    /// via `Frame::render_widget` + `set_cursor_line_style`).
    pub fn new(_prompt_label: &str, theme: &Theme) -> Self {
        let mut inner = TextArea::default();
        // Glyph-wrap so CJK + emoji wrap on display-width boundaries.
        // Matches `Martty::ComposerEditor::new` (`src/input/composer.rs:220-237`).
        inner.set_wrap_mode(WrapMode::Glyph);
        // Disable the widget's underline so it cannot fight the per-frame
        // theme. Keyboard selection uses reversed cells.
        inner.set_cursor_line_style(Style::default());
        inner
            .set_selection_style(Style::default().add_modifier(ratatui::style::Modifier::REVERSED));
        // Theme-aware base style. The `theme` is consumed for the
        // initial colour; subsequent per-frame style is owned by the
        // render path via [`Self::set_style`].
        let _ = theme; // silence unused warning until per-frame style lands
        Self {
            inner,
            paste_burst: PasteBurst::new(),
            wrap: WrapMode::Glyph,
        }
    }

    /// Classify a key into a high-level `TextAreaAction` and apply it.
    /// Returns `true` if the key was consumed.
    ///
    /// Mirrors Martty `app.rs:6273-6330` "Action dispatch" — call sites
    /// receive a flat enum and never need to know about the underlying
    /// `Input`/`Key` shapes.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        // Filter release events the same way Martty does
        // (`src/app.rs:4746`). Without this, holding a key down emits
        // release→press→release triplets and double-handles them.
        if key.kind == KeyEventKind::Release {
            return false;
        }
        let Some(action) = classify_action(key) else {
            return false;
        };
        self.dispatch(action)
    }

    /// Apply a pre-classified action. Most callers should prefer
    /// [`Self::handle_key`]; this is the seam used by P18.4's
    /// `Composer::dispatch` and by tests.
    pub fn dispatch(&mut self, action: TextAreaAction) -> bool {
        match action {
            TextAreaAction::Insert(c) => {
                self.inner.insert_char(c);
                true
            }
            TextAreaAction::InsertString(s) => self.inner.insert_str(s),
            TextAreaAction::Newline => {
                self.inner.insert_newline();
                true
            }
            TextAreaAction::Backspace => self.inner.delete_char(),
            TextAreaAction::DeleteForward => self.inner.delete_next_char(),
            TextAreaAction::Undo => self.inner.undo(),
            TextAreaAction::Redo => self.inner.redo(),
            TextAreaAction::MoveLeft => {
                self.inner.move_cursor(CursorMove::Back);
                true
            }
            TextAreaAction::MoveRight => {
                self.inner.move_cursor(CursorMove::Forward);
                true
            }
            TextAreaAction::MoveUp => {
                self.inner.move_cursor(CursorMove::Up);
                true
            }
            TextAreaAction::MoveDown => {
                self.inner.move_cursor(CursorMove::Down);
                true
            }
            TextAreaAction::MoveLineStart => {
                self.inner.move_cursor(CursorMove::Head);
                true
            }
            TextAreaAction::MoveLineEnd => {
                self.inner.move_cursor(CursorMove::End);
                true
            }
            TextAreaAction::SelectLeft => {
                self.inner.start_selection();
                self.inner.move_cursor(CursorMove::Back);
                true
            }
            TextAreaAction::SelectRight => {
                self.inner.start_selection();
                self.inner.move_cursor(CursorMove::Forward);
                true
            }
            TextAreaAction::SelectUp => {
                self.inner.start_selection();
                self.inner.move_cursor(CursorMove::Up);
                true
            }
            TextAreaAction::SelectDown => {
                self.inner.start_selection();
                self.inner.move_cursor(CursorMove::Down);
                true
            }
            TextAreaAction::DeleteWord => self.inner.delete_word(),
            TextAreaAction::DeleteNextWord => self.inner.delete_next_word(),
            TextAreaAction::DeleteLine => self.inner.delete_line_by_head(),
            TextAreaAction::DeleteLineEnd => self.inner.delete_line_by_end(),
            TextAreaAction::Cut => self.inner.cut(),
            TextAreaAction::Copy => {
                self.inner.copy();
                true
            }
            TextAreaAction::Paste => self.inner.paste(),
            TextAreaAction::SelectAll => {
                self.inner.select_all();
                true
            }
            TextAreaAction::PageUp => {
                self.inner.scroll(Scrolling::PageUp);
                true
            }
            TextAreaAction::PageDown => {
                self.inner.scroll(Scrolling::PageDown);
                true
            }
        }
    }

    /// Raw passthrough to the underlying `TextArea::input` for callers
    /// that need to inject a synthesised `Input` (e.g. plugin-emitted
    /// text). Most code paths should use [`Self::dispatch`] instead.
    pub fn input(&mut self, input: impl Into<Input>) -> bool {
        self.inner.input(input)
    }

    /// Per-frame style. Callers (P18.4 `Composer::render`) invoke this
    /// before every [`Self::render`]. Martty `src/ui.rs:3181`.
    pub fn set_style(&mut self, style: Style) {
        self.inner.set_style(style);
    }

    /// Per-frame cursor style. Martty `src/ui.rs:3182-3186`.
    pub fn set_cursor_style(&mut self, style: Style) {
        self.inner.set_cursor_style(style);
    }

    /// Per-frame placeholder text (rendered when the buffer is empty).
    pub fn set_placeholder(&mut self, text: &str) {
        self.inner.set_placeholder_text(text);
    }

    /// Render into a `Frame`. Caller passes the inner area *excluding*
    /// any chrome — P18.8's `Composer::render` carves a `Block::TOP`
    /// border out of the composer rect first.
    ///
    /// Mirrors Martty `src/ui.rs:3187` — `f.render_widget(&*ta, area)`,
    /// no block wrap.
    pub fn render(
        &self,
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        chrome: Chrome<'_>,
    ) {
        match chrome {
            Chrome::Bare => frame.render_widget(&self.inner, area),
            Chrome::With(block) => {
                let inner = block.inner(area);
                frame.render_widget(block, area);
                frame.render_widget(&self.inner, inner);
            }
        }
    }

    /// Underlying mutable reference — escape hatch for advanced callers
    /// that need APIs not surfaced (e.g. `set_tab_length`). Most code
    /// should stay on the adapter surface.
    pub fn inner_mut(&mut self) -> &mut TextArea<'static> {
        &mut self.inner
    }

    /// Underlying shared reference — for read-only access (e.g. tests).
    pub fn inner(&self) -> &TextArea<'static> {
        &self.inner
    }

    /// Current buffer as `Vec<String>` (one per line, no trailing newline).
    pub fn lines(&self) -> Vec<String> {
        self.inner.lines().to_vec()
    }

    /// Joined buffer. Trailing newlines collapse to a single line break.
    pub fn text(&self) -> String {
        self.inner.lines().join("\n")
    }

    /// Replace the buffer with `text`. Splits on `\n`.
    pub fn set_text(&mut self, text: &str) {
        let lines: Vec<String> = if text.is_empty() {
            vec![String::new()]
        } else {
            text.split('\n').map(|s| s.to_string()).collect()
        };
        self.inner = TextArea::new(lines);
        self.inner.set_wrap_mode(self.wrap);
        self.inner.set_cursor_line_style(Style::default());
        self.inner
            .set_selection_style(Style::default().add_modifier(ratatui::style::Modifier::REVERSED));
    }

    /// Clear the buffer to a single empty line.
    pub fn clear(&mut self) {
        self.inner.select_all();
        self.inner.cut();
    }

    /// Select all text and copy it to the internal clipboard.
    pub fn select_all(&mut self) {
        self.inner.select_all();
        self.inner.copy();
    }

    /// Configuration: tab insertion length in spaces.
    pub fn set_tab_length(&mut self, len: u8) {
        self.inner.set_tab_length(len);
    }

    /// Configuration: hard-tab indent (false = soft spaces).
    /// `false` matches TS pi-tui behaviour.
    pub fn set_hard_tab_indent(&mut self, enabled: bool) {
        self.inner.set_hard_tab_indent(enabled);
    }

    /// Wrap mode. Default `WrapMode::Glyph` (CJK / emoji safe).
    pub fn set_wrap_mode(&mut self, mode: WrapMode) {
        self.wrap = mode;
        self.inner.set_wrap_mode(mode);
    }

    /// `true` if a selection range is currently active.
    pub fn is_selecting(&self) -> bool {
        self.inner.is_selecting()
    }

    /// Borrow the `PasteBurst` classifier so the caller can feed raw
    /// bytes from a paste event (P18.4 + P18.7 wiring).
    pub fn paste_burst_mut(&mut self) -> &mut PasteBurst {
        &mut self.paste_burst
    }

    /// Whether the last observed burst exceeds the threshold for the
    /// given idle interval. Returns `None` if no burst is in flight.
    ///
    /// Wraps [`PasteBurst::flush_if_due`]; P18.4 + P18.7 wiring owns
    /// the `now: Instant` clock.
    pub fn take_paste_burst(&mut self, now: Instant) -> Option<String> {
        self.paste_burst.flush_if_due(now)
    }
}

// Compile-time check: the `KeyEvent` shape consumed by
// `TextArea::input` is reachable through `Input` (`Input: From<KeyEvent>`,
// see `ratatui-textarea-0.9.2/src/input/crossterm.rs:41`). This
// documents the type relationship for downstream `input(...)` callers
// without exposing it as part of the public surface.
const _: fn(KeyEvent) -> Input = |k| Input::from(k);
