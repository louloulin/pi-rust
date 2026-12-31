//! `Composer` — Phase 18 / P18.4 composer widget.
//!
//! `Composer` is the App's **single** source of truth for the draft. It
//! owns the [`Editor`] (buffer, chips, history, reverse search,
//! autocomplete, undo) and a [`TextAreaBridge`] that renders that same
//! buffer through `ratatui_textarea`.
//!
//! # Why the two live together
//!
//! P18.4d-2/d-3 migrated a handful of `App` read sites from `App.prompt`
//! to `App.composer()` while the write sites still targeted `Prompt`'s
//! editor. Two independent stores meant every such migration silently
//! changed behaviour: `App::history_search_active()` read a composer that
//! nothing ever wrote to, so the `reverse-i-search` footer stopped
//! rendering. The fix is structural — the Composer *is* the editor, so
//! `prompt.editor()` and `composer()` are the same buffer and a call site
//! may use either name.
//!
//! `Composer` currently delegates every editing operation to [`Editor`],
//! which is the legacy implementation slated for replacement by the
//! `TextArea`-backed widget in P18.4e. The facade boundary is exactly
//! where that swap happens: call sites already address the composer, so
//! the editor inside can be exchanged without a second migration.
//!
//! Reference: `crates/pi-tui/src/components/editor.rs` (4581 lines).
//! `crates/pi-tui/src/components/prompt.rs` owns the [`Composer`] and
//! exposes it as the composer's public surface.

use crossterm::event::{KeyEvent, KeyEventKind};
use pi_protocol::ImageContent;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::WidgetRef;

use crate::adapters::textarea::TextAreaBridge;
use crate::components::autocomplete::AutocompleteItem;
use crate::components::editor::{
    Editor, EditorAction, HistoryEntry as EditorHistoryEntry, HistorySearchDirection,
    HistorySearchStatus, PasteInsertOutcome,
};
use crate::core::input_parse::{InputEvent, PasteBurst};
use crate::theme::Theme;

pub use crate::components::editor::{
    DEFAULT_AUTOCOMPLETE_MAX_VISIBLE, MAX_AUTOCOMPLETE_MAX_VISIBLE, MIN_AUTOCOMPLETE_MAX_VISIBLE,
};

/// Bash-mode prefix. When the buffer starts with `!`, the composer
/// enters bash mode and routes the entered command to the agent's
/// `run_bash` action instead of `submit_text`.
pub const BASH_MODE_PREFIX: char = '!';

/// Result of dispatching a key event through [`Composer::handle_key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerOutcome {
    /// The key was consumed by the composer.
    Consumed,
    /// The key should be submitted (Enter with non-empty buffer).
    Submit(String),
    /// The key should trigger bash mode (Enter with `!` prefix).
    BashSubmit(String),
    /// The key was not consumed — let the parent App handle it.
    Ignored,
}

/// History entry — a single previously-submitted message.
#[derive(Debug, Clone)]
pub struct HistoryEntry {
    /// The submitted text (post-trim).
    pub text: String,
}

/// Composer state. One per `App`. Constructed via [`Composer::new`].
#[derive(Debug, Clone)]
pub struct Composer {
    /// The authoritative draft: buffer, chips, history, reverse search,
    /// autocomplete, undo. Every editing method below forwards here.
    editor: Editor,
    /// Renderer for [`Self::editor`]'s buffer. Synced from the editor
    /// immediately before each draw; holds no state of its own.
    bridge: TextAreaBridge,
    placeholder: String,
    /// Whether this composer currently holds keyboard focus. Drives the
    /// focus-dependent cursor style — when the focus moves elsewhere the
    /// reversed glyph fades, which matches TS `Input.focused` being
    /// flipped by `TuiBase.setFocus` (`packages/tui/src/components/input.ts:92`,
    /// `packages/tui/src/tui.ts:554-621`).
    ///
    /// Defaults to `true` so a freshly-built composer — the only one the
    /// `App` ever constructs — paints normally; `Prompt` and the dialog
    /// host flip it when the focus moves.
    focused: bool,
}

impl Composer {
    /// Build a composer for the current theme.
    ///
    /// The composer starts empty — no buffer text, no placeholder — which
    /// matches TS `Input` (`packages/tui/src/components/input.ts:65-127`):
    /// `value` defaults to `""`, `placeholder` defaults to `""`, and there
    /// is no built-in hint. Callers that want a hint set one through
    /// [`Composer::set_placeholder`].
    pub fn new(theme: &Theme) -> Self {
        Self {
            editor: Editor::new(),
            bridge: TextAreaBridge::new("", theme),
            placeholder: String::new(),
            focused: true,
        }
    }

    // -----------------------------------------------------------------
    // Focus
    // -----------------------------------------------------------------

    /// Whether this composer currently holds keyboard focus. Mirrors the
    /// TS `Input.focused` flag (`packages/tui/src/components/input.ts:92`)
    /// that the parent flips when focus moves between widgets.
    pub fn is_focused(&self) -> bool {
        self.focused
    }

    /// Set whether this composer currently holds keyboard focus.
    /// `sync_bridge` reads this on the next draw to choose between the
    /// reversed cursor glyph and the unfocused default.
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }

    // -----------------------------------------------------------------
    // The shared store
    // -----------------------------------------------------------------

    /// Borrow the authoritative editor. Identical to what
    /// `Prompt::editor()` returns — the App has one draft, reachable
    /// through either name.
    pub fn editor(&self) -> &Editor {
        &self.editor
    }

    /// Mutable borrow of the authoritative editor.
    pub fn editor_mut(&mut self) -> &mut Editor {
        &mut self.editor
    }

    // -----------------------------------------------------------------
    // Buffer
    // -----------------------------------------------------------------

    /// Placeholder text shown when the buffer is empty.
    pub fn set_placeholder(&mut self, text: impl Into<String>) {
        self.placeholder = text.into();
    }

    /// The placeholder text.
    pub fn placeholder(&self) -> &str {
        &self.placeholder
    }

    /// Current draft text, chip sentinels expanded to their `[Image #N]`
    /// labels (upstream `getText()`).
    pub fn text(&self) -> String {
        self.editor.display_text()
    }

    /// The draft with paste markers expanded (upstream `getExpandedText`).
    pub fn expanded_text(&self) -> String {
        self.editor.expanded_text()
    }

    /// Replace the buffer with `text`. Splits on `\n`.
    pub fn set_text(&mut self, text: &str) {
        self.editor.set_text(text);
    }

    /// Clear the buffer without touching history.
    pub fn clear(&mut self) {
        self.editor.clear();
    }

    /// Whether the buffer is empty.
    pub fn is_empty(&self) -> bool {
        self.editor.is_empty()
    }

    /// Whether bash mode is currently active (buffer starts with `!`).
    pub fn is_bash_mode(&self) -> bool {
        self.editor
            .text()
            .trim_start()
            .starts_with(BASH_MODE_PREFIX)
    }

    /// Alias for [`Self::is_bash_mode`], matching the legacy
    /// `Prompt::bash_mode` spelling used by some call sites.
    pub fn bash_mode(&self) -> bool {
        self.is_bash_mode()
    }

    /// Cursor offset within [`Self::text`] — a *display* offset, with each
    /// image chip counted as its full `[Image #N]` label. This is the
    /// offset [`Self::place_cursor`] accepts, so a before/after comparison
    /// around a click is meaningful.
    pub fn cursor(&self) -> usize {
        self.editor.display_cursor()
    }

    /// Visual (wrap-aware) row count of the draft, measured after the
    /// last render.
    pub fn visual_row_count(&self) -> usize {
        self.editor.visual_row_count()
    }

    /// Set the wrap width the editor measures vertical motion against.
    /// The App hands this over before every key press so the caret and
    /// the renderer agree on which row it is on.
    pub fn set_visual_width(&mut self, width: usize) {
        self.editor.set_visual_width(width);
    }

    /// Set how many rows the composer may occupy — the page size for
    /// `PageUp` / `PageDown`.
    pub fn set_page_rows(&mut self, rows: usize) {
        self.editor.set_page_rows(rows);
    }

    // -----------------------------------------------------------------
    // Editing
    // -----------------------------------------------------------------

    /// Insert a literal string at the cursor (newlines included).
    pub fn insert_str(&mut self, text: &str) {
        self.editor.insert_str(text);
    }

    /// Insert a paste payload (folded marker + content + undo unit).
    pub fn insert_paste(&mut self, text: &str) -> PasteInsertOutcome {
        self.editor.insert_paste(text)
    }

    /// Whether the next paste should announce that its content was
    /// recalled from a previous session.
    pub fn take_stale_paste_notice(&mut self) -> bool {
        self.editor.take_stale_paste_notice()
    }

    /// Cut up to `n` characters before the cursor and return them.
    pub fn cut_chars_before_cursor(&mut self, n: usize) -> String {
        self.editor.cut_chars_before_cursor(n)
    }

    /// Place the caret at a *display* offset — an index into
    /// [`Self::text`]. Returns whether anything changed.
    pub fn place_cursor(&mut self, display: usize) -> bool {
        !matches!(
            self.editor.place_display_cursor(display),
            EditorAction::None
        )
    }

    /// Paste-marker ids standing in the draft.
    pub fn paste_marker_ids(&self) -> Vec<u32> {
        self.editor.paste_marker_ids()
    }

    /// Borrow the underlying `PasteBurst` classifier.
    pub fn paste_burst_mut(&mut self) -> &mut PasteBurst {
        self.bridge.paste_burst_mut()
    }

    // -----------------------------------------------------------------
    // Image chips
    // -----------------------------------------------------------------

    /// The pasted image chips attached to the draft, in buffer order.
    pub fn images(&self) -> &[ImageContent] {
        self.editor.image_attachments()
    }

    /// Number of image chips attached to the draft.
    pub fn image_count(&self) -> usize {
        self.editor.image_count()
    }

    /// Attach an image chip to the draft.
    pub fn insert_image(&mut self, image: ImageContent) {
        let _ = self.editor.insert_image(image);
    }

    // -----------------------------------------------------------------
    // History
    // -----------------------------------------------------------------

    /// Append an entry to the history. Caller is responsible for
    /// trimming / deduping; we just store.
    pub fn push_history(&mut self, entry: HistoryEntry) {
        self.editor.push_history(entry.text);
    }

    /// Push a submitted draft, chips included, so a later `Up` /
    /// `Ctrl+R` recall restores the attachments too.
    pub fn push_history_entry(&mut self, entry: EditorHistoryEntry) {
        self.editor.push_history_entry(entry);
    }

    /// Number of history entries.
    pub fn history_len(&self) -> usize {
        self.editor.history_len()
    }

    /// Walk one step back in history. Returns whether the draft changed.
    pub fn history_prev(&mut self) -> bool {
        matches!(self.editor.history_prev(), EditorAction::Changed)
    }

    /// Walk one step forward in history. Returns whether the draft
    /// changed.
    pub fn history_next(&mut self) -> bool {
        matches!(self.editor.history_next(), EditorAction::Changed)
    }

    /// Drop the in-memory history entries — the `/clear` path. The
    /// cross-session file is kept, so the next launch can still recall
    /// what was submitted.
    pub fn clear_history(&mut self) {
        self.editor.clear_history();
    }

    // -----------------------------------------------------------------
    // Reverse history search (`Ctrl+R`)
    // -----------------------------------------------------------------

    /// `true` while a reverse history search owns the composer.
    pub fn history_search_active(&self) -> bool {
        self.editor.history_search_active()
    }

    /// The reverse-search query, or `None` when no search is open.
    pub fn history_search_query(&self) -> Option<String> {
        self.editor.history_search_query().map(str::to_string)
    }

    /// Reverse-search status (`Match` / `NoMatch`).
    pub fn history_search_status(&self) -> Option<HistorySearchStatus> {
        self.editor.history_search_status()
    }

    /// Number of matches the open search found (0 while closed).
    pub fn history_search_match_count(&self) -> usize {
        self.editor.history_search_match_count()
    }

    /// Open a reverse history search without previewing anything yet.
    pub fn begin_history_search(&mut self) {
        let _ = self.editor.begin_history_search();
    }

    /// Cancel the active search and restore the pre-search draft.
    pub fn cancel_history_search(&mut self) {
        let _ = self.editor.cancel_history_search();
    }

    /// Move the open search to an older / newer match.
    pub fn history_search_step(&mut self, direction: HistorySearchDirection) {
        let _ = self.editor.history_search_step(direction);
    }

    // -----------------------------------------------------------------
    // Autocomplete
    // -----------------------------------------------------------------

    /// `true` when the autocomplete popover is currently showing.
    pub fn is_showing_autocomplete(&self) -> bool {
        self.editor.is_showing_autocomplete()
    }

    /// Items currently shown in the autocomplete popover.
    pub fn autocomplete_items(&self) -> &[AutocompleteItem] {
        self.editor.autocomplete_items()
    }

    /// Highlighted index in the autocomplete popover.
    pub fn autocomplete_selected(&self) -> usize {
        self.editor.autocomplete_selected()
    }

    /// Highlighted autocomplete index setter.
    pub fn set_autocomplete_selected(&mut self, index: usize) {
        self.editor.set_autocomplete_selected(index);
    }

    /// Dropdown height in rows.
    pub fn autocomplete_max_visible(&self) -> usize {
        self.editor.autocomplete_max_visible()
    }

    /// Set the dropdown height (rows), clamped to
    /// [`MIN_AUTOCOMPLETE_MAX_VISIBLE`]..=[`MAX_AUTOCOMPLETE_MAX_VISIBLE`].
    pub fn set_autocomplete_max_visible(&mut self, rows: usize) {
        self.editor.set_autocomplete_max_visible(rows);
    }

    /// Apply the highlighted candidate. Returns the accepted text, or
    /// `None` when nothing was applied.
    pub fn accept_autocomplete(&mut self) -> Option<String> {
        match self.editor.accept_autocomplete() {
            EditorAction::Changed => Some(self.editor.display_text()),
            _ => None,
        }
    }

    // -----------------------------------------------------------------
    // Key handling
    // -----------------------------------------------------------------

    /// Handle a key event. Returns the [`ComposerOutcome`] the parent App
    /// should action on.
    pub fn handle_key(&mut self, key: KeyEvent) -> ComposerOutcome {
        if key.kind == KeyEventKind::Release {
            return ComposerOutcome::Ignored;
        }
        match self.editor.handle_event(InputEvent::from(key)) {
            EditorAction::None => ComposerOutcome::Ignored,
            EditorAction::Changed => ComposerOutcome::Consumed,
            EditorAction::Submit(text) => {
                let trimmed = text.trim_end().to_string();
                if trimmed.is_empty() {
                    return ComposerOutcome::Ignored;
                }
                if self.is_bash_mode() {
                    let payload = trimmed.trim_start_matches(BASH_MODE_PREFIX).to_string();
                    ComposerOutcome::BashSubmit(payload)
                } else {
                    ComposerOutcome::Submit(trimmed)
                }
            }
            // `Interrupt` / `Eof` are App-level control-plane signals the
            // legacy `PromptAction` carried; the App reads them from
            // `Prompt::handle_key`, which still owns that path.
            EditorAction::Interrupt | EditorAction::Eof => ComposerOutcome::Ignored,
        }
    }

    // -----------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------

    /// Per-frame base style — Martty `src/ui.rs:3181`.
    pub fn set_style(&mut self, style: Style) {
        self.bridge.set_style(style);
    }

    /// Per-frame cursor style — Martty `src/ui.rs:3182-3186`.
    pub fn set_cursor_style(&mut self, style: Style) {
        self.bridge.set_cursor_style(style);
    }

    /// Per-frame placeholder text.
    pub fn refresh_placeholder(&mut self) {
        let placeholder = self.placeholder.clone();
        self.bridge.set_placeholder(&placeholder);
    }

    /// Copy the editor's buffer into the renderer and apply the
    /// per-frame styles. `TextAreaBridge` holds no state of its own, so
    /// this is the only place the two representations meet.
    fn sync_bridge(&mut self) {
        let text = self.editor.display_text();
        if self.bridge.text() != text {
            self.bridge.set_text(&text);
        }
        let placeholder = if self.editor.is_empty() {
            self.placeholder.clone()
        } else {
            String::new()
        };
        self.bridge.set_placeholder(&placeholder);
        let cursor_style = if self.focused {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default()
        };
        self.bridge.set_cursor_style(cursor_style);
    }

    /// Render the composer at `area`. The caller carves the rect (e.g. a
    /// `Layout` chunk); `Composer` draws no chrome — Martty
    /// `src/ui.rs:3187`.
    pub fn render(&mut self, frame: &mut ratatui::Frame, area: ratatui::layout::Rect) {
        self.sync_bridge();
        frame.render_widget(self.bridge.inner(), area);
    }

    /// Render to a Buffer directly (used by tests).
    pub fn render_to_buffer(
        &mut self,
        buf: &mut ratatui::buffer::Buffer,
        area: ratatui::layout::Rect,
    ) {
        self.sync_bridge();
        self.bridge.inner().render_ref(area, buf);
    }

    /// Borrow the underlying `TextAreaBridge` (read-only).
    pub fn bridge(&self) -> &TextAreaBridge {
        &self.bridge
    }

    /// Borrow the underlying `TextAreaBridge` (mutable) for advanced
    /// configuration the composer doesn't surface (tab length, hard-tab
    /// indent, wrap mode).
    pub fn bridge_mut(&mut self) -> &mut TextAreaBridge {
        &mut self.bridge
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::input_parse::KeyModifiers as KeyMods;
    use crossterm::event::{KeyCode, KeyEventState, KeyModifiers};

    fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: mods,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    fn test_theme() -> Theme {
        crate::theme::builtin_theme("dark", crate::theme::ColorMode::TrueColor).expect("dark theme")
    }

    #[test]
    fn placeholder_round_trips() {
        let mut c = Composer::new(&test_theme());
        c.set_placeholder("Hello");
        assert_eq!(c.placeholder(), "Hello");
    }

    #[test]
    fn new_composer_has_no_default_placeholder() {
        // P30 — matches TS `Input`'s constructor default of `placeholder: ""`
        // (`packages/tui/src/components/input.ts:123-127`). The previous
        // Rust default ("Type a message — /help for commands") was an
        // accidental seed; callers that want a hint set one explicitly
        // (the interactive driver does, see `interactive/mod.rs:311`).
        let c = Composer::new(&test_theme());
        assert_eq!(c.placeholder(), "");
        assert!(c.is_empty());
    }

    #[test]
    fn text_round_trips() {
        let mut c = Composer::new(&test_theme());
        c.set_text("hello\nworld");
        assert_eq!(c.text(), "hello\nworld");
        c.clear();
        assert!(c.is_empty());
    }

    #[test]
    fn enter_with_empty_buffer_is_ignored() {
        let mut c = Composer::new(&test_theme());
        let outcome = c.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(outcome, ComposerOutcome::Ignored);
    }

    #[test]
    fn enter_submits_non_empty_buffer() {
        let mut c = Composer::new(&test_theme());
        c.set_text("hello world");
        let outcome = c.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(outcome, ComposerOutcome::Submit("hello world".to_string()));
    }

    #[test]
    fn shift_enter_inserts_newline() {
        let mut c = Composer::new(&test_theme());
        c.set_text("line1");
        let outcome = c.handle_key(key(KeyCode::Enter, KeyModifiers::SHIFT));
        assert_eq!(outcome, ComposerOutcome::Consumed);
        let text = c.text();
        assert!(text.contains('\n'), "expected newline, got {text:?}");
    }

    #[test]
    fn bash_mode_enter_submits_with_payload() {
        let mut c = Composer::new(&test_theme());
        c.set_text("!ls -la");
        assert!(c.is_bash_mode());
        let outcome = c.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(outcome, ComposerOutcome::BashSubmit("ls -la".to_string()));
    }

    #[test]
    fn history_prev_next_walk() {
        let mut c = Composer::new(&test_theme());
        c.push_history(HistoryEntry {
            text: "first".into(),
        });
        c.push_history(HistoryEntry {
            text: "second".into(),
        });
        c.push_history(HistoryEntry {
            text: "third".into(),
        });
        assert_eq!(c.history_len(), 3);

        c.set_text("draft");
        assert!(c.history_prev()); // → "third"
        assert_eq!(c.text(), "third");
        assert!(c.history_prev()); // → "second"
        assert_eq!(c.text(), "second");
        assert!(c.history_next()); // → "third"
        assert_eq!(c.text(), "third");
        assert!(c.history_next()); // → restores draft
        assert_eq!(c.text(), "draft");
    }

    #[test]
    fn release_event_is_ignored() {
        let mut c = Composer::new(&test_theme());
        let mut release = key(KeyCode::Enter, KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;
        assert_eq!(c.handle_key(release), ComposerOutcome::Ignored);
    }

    #[test]
    fn printable_char_inserts() {
        let mut c = Composer::new(&test_theme());
        let outcome = c.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE));
        assert_eq!(outcome, ComposerOutcome::Consumed);
        assert_eq!(c.text(), "a");
    }

    #[test]
    fn paste_burst_mut_borrows_classifier() {
        use std::time::Instant;
        let mut c = Composer::new(&test_theme());
        assert!(c.paste_burst_mut().flush_if_due(Instant::now()).is_none());
    }

    #[test]
    fn autocomplete_max_visible_defaults_to_five() {
        let c = Composer::new(&test_theme());
        assert_eq!(
            c.autocomplete_max_visible(),
            DEFAULT_AUTOCOMPLETE_MAX_VISIBLE
        );
        assert_eq!(DEFAULT_AUTOCOMPLETE_MAX_VISIBLE, 5);
    }

    #[test]
    fn autocomplete_max_visible_clamps_in_setter() {
        let mut c = Composer::new(&test_theme());
        c.set_autocomplete_max_visible(0);
        assert_eq!(c.autocomplete_max_visible(), MIN_AUTOCOMPLETE_MAX_VISIBLE);
        c.set_autocomplete_max_visible(100);
        assert_eq!(c.autocomplete_max_visible(), MAX_AUTOCOMPLETE_MAX_VISIBLE);
        c.set_autocomplete_max_visible(7);
        assert_eq!(c.autocomplete_max_visible(), 7);
    }

    #[test]
    fn visual_row_count_tracks_the_draft() {
        let mut c = Composer::new(&test_theme());
        assert_eq!(c.visual_row_count(), 1); // single empty line
        c.set_text("alpha\nbeta\ngamma");
        assert_eq!(c.visual_row_count(), 3);
        c.clear();
        assert_eq!(c.visual_row_count(), 1);
    }

    // ---- focus state -------------------------------------------------

    #[test]
    fn composer_starts_focused() {
        // Mirrors TS `Input`'s constructor (`packages/tui/src/components/input.ts:123-127`):
        // a freshly-built composer — the only one the App ever makes — is
        // the focus owner until something else claims focus.
        let c = Composer::new(&test_theme());
        assert!(c.is_focused());
    }

    #[test]
    fn set_focused_flips_the_focus_flag() {
        let mut c = Composer::new(&test_theme());
        c.set_focused(false);
        assert!(!c.is_focused());
        c.set_focused(true);
        assert!(c.is_focused());
    }

    #[test]
    fn render_applies_reversed_cursor_only_when_focused() {
        // P31 — cursor style is focus-driven. A render while focused
        // produces the reversed cursor glyph (matches TS `Input.focused`
        // painting `CURSOR_MARKER` only when `focused === true`,
        // `packages/tui/src/components/input.ts:1030`); a render while
        // not focused falls back to the default style (no extra glyph).
        use ratatui::style::Modifier;
        let mut c = Composer::new(&test_theme());
        assert!(c.is_focused());
        let area = ratatui::layout::Rect::new(0, 0, 20, 1);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        c.render_to_buffer(&mut buf, area);
        let bridge = c.bridge().inner().cursor_style();
        assert!(
            bridge.add_modifier.contains(Modifier::REVERSED),
            "focused cursor should carry REVERSED, got {bridge:?}"
        );

        let mut c2 = Composer::new(&test_theme());
        c2.set_focused(false);
        let mut buf2 = ratatui::buffer::Buffer::empty(area);
        c2.render_to_buffer(&mut buf2, area);
        let unfocused = c2.bridge().inner().cursor_style();
        assert!(
            !unfocused.add_modifier.contains(Modifier::REVERSED),
            "unfocused cursor must NOT carry REVERSED, got {unfocused:?}"
        );
    }

    #[test]
    fn placeholder_renders_when_empty_regardless_of_focus() {
        // TS Input.render (`packages/tui/src/components/input.ts:967-977`)
        // paints the placeholder whenever `value` is empty and `placeholder`
        // is non-empty — focus is independent of that decision. We pin
        // this so a future focus refactor does not silently drop the hint
        // for an unfocused composer that happens to be empty.
        use ratatui::buffer::Buffer;
        let mut c = Composer::new(&test_theme());
        c.set_placeholder("type a prompt");
        c.set_focused(false);
        let area = ratatui::layout::Rect::new(0, 0, 30, 1);
        let mut buf = Buffer::empty(area);
        c.render_to_buffer(&mut buf, area);
        let row: String = (0..area.width)
            .map(|x| buf.cell((x, 0)).unwrap().symbol().to_string())
            .collect();
        assert!(
            row.contains("type a prompt"),
            "placeholder should still render while unfocused, got {row:?}"
        );
    }

    // ---- reverse history search, driven through the facade -------------

    fn ctrl(code: KeyCode) -> KeyEvent {
        key(code, KeyModifiers::CONTROL)
    }

    #[test]
    fn history_search_inactive_by_default() {
        let c = Composer::new(&test_theme());
        assert!(!c.history_search_active());
        assert_eq!(c.history_search_query(), None);
        assert_eq!(c.history_search_status(), None);
        assert_eq!(c.history_search_match_count(), 0);
    }

    #[test]
    fn history_search_query_grows_and_previews_newest_match() {
        let mut c = Composer::new(&test_theme());
        c.push_history(HistoryEntry {
            text: "alpha".into(),
        });
        c.push_history(HistoryEntry {
            text: "beta".into(),
        });

        assert_eq!(
            c.handle_key(ctrl(KeyCode::Char('r'))),
            ComposerOutcome::Consumed
        );
        assert!(c.history_search_active());

        for ch in "alp".chars() {
            assert_eq!(
                c.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE)),
                ComposerOutcome::Consumed
            );
        }
        assert_eq!(c.history_search_query().as_deref(), Some("alp"));
        assert_eq!(c.text(), "alpha");
        assert_eq!(c.history_search_match_count(), 1);
        assert_eq!(c.history_search_status(), Some(HistorySearchStatus::Match));
    }

    #[test]
    fn history_search_esc_restores_draft() {
        let mut c = Composer::new(&test_theme());
        c.push_history(HistoryEntry {
            text: "alpha".into(),
        });
        c.set_text("draft");

        assert_eq!(
            c.handle_key(ctrl(KeyCode::Char('r'))),
            ComposerOutcome::Consumed
        );
        assert_eq!(
            c.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE)),
            ComposerOutcome::Consumed
        );
        assert_eq!(c.text(), "alpha");
        assert_eq!(
            c.handle_key(key(KeyCode::Esc, KeyModifiers::NONE)),
            ComposerOutcome::Consumed
        );
        assert!(!c.history_search_active());
        assert_eq!(c.text(), "draft");
    }

    #[test]
    fn history_search_enter_accepts_preview() {
        let mut c = Composer::new(&test_theme());
        c.push_history(HistoryEntry {
            text: "alpha".into(),
        });
        c.set_text("draft");

        assert_eq!(
            c.handle_key(ctrl(KeyCode::Char('r'))),
            ComposerOutcome::Consumed
        );
        assert_eq!(
            c.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE)),
            ComposerOutcome::Consumed
        );
        assert_eq!(
            c.handle_key(key(KeyCode::Enter, KeyModifiers::NONE)),
            ComposerOutcome::Consumed
        );
        assert!(!c.history_search_active());
        assert_eq!(c.text(), "alpha");
    }

    #[test]
    fn history_search_ctrl_r_steps_older() {
        let mut c = Composer::new(&test_theme());
        c.push_history(HistoryEntry {
            text: "alpha".into(),
        });
        c.push_history(HistoryEntry {
            text: "beta".into(),
        });
        c.push_history(HistoryEntry {
            text: "gamma".into(),
        });

        assert_eq!(
            c.handle_key(ctrl(KeyCode::Char('r'))),
            ComposerOutcome::Consumed
        );
        assert_eq!(
            c.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE)),
            ComposerOutcome::Consumed
        );
        assert_eq!(c.text(), "gamma");
        assert_eq!(c.history_search_match_count(), 3);
        assert_eq!(
            c.handle_key(ctrl(KeyCode::Char('r'))),
            ComposerOutcome::Consumed
        );
        assert_eq!(c.text(), "beta");
        // `historySearchNext` ships unbound (Ctrl+S is upstream's); inside an
        // open search `cursorDown` steps to the newer match.
        assert_eq!(
            c.handle_key(key(KeyCode::Down, KeyModifiers::NONE)),
            ComposerOutcome::Consumed
        );
        assert_eq!(c.text(), "gamma");
    }

    /// `Prompt::editor()` and `Composer` address the same buffer — the
    /// property P18.4d-4 exists to establish.
    #[test]
    fn composer_and_editor_share_one_buffer() {
        let mut c = Composer::new(&test_theme());
        c.set_text("shared");
        assert_eq!(c.editor().text(), "shared");
        c.editor_mut().insert_str("!");
        assert_eq!(c.text(), "shared!");
    }

    /// Drive the facade with the legacy `Key` type to confirm the
    /// conversion path the App uses is wired.
    #[test]
    fn legacy_key_type_reaches_the_editor() {
        let mut c = Composer::new(&test_theme());
        c.editor_mut()
            .handle_key(crate::core::input_parse::Key::new(
                crate::core::input_parse::KeyCode::Char('x'),
                KeyMods::NONE,
            ));
        assert_eq!(c.text(), "x");
    }
}
