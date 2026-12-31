//! `Input` — a single-line text input with horizontal scrolling.
//!
//! Port of upstream `Input` (`packages/tui/src/components/input.ts`):
//!
//! * a byte-offset cursor that always sits on a grapheme-cluster boundary
//!   (left/right/backspace/delete step whole clusters, like upstream's
//!   `Intl.Segmenter` walk);
//! * horizontal scrolling that keeps the cursor centred once the value is
//!   wider than the row, measured in terminal columns;
//! * word navigation and word deletion through
//!   [`crate::utils::word_navigation`];
//! * an Emacs kill ring (`deleteToLineStart` / `deleteToLineEnd` /
//!   `deleteWord*` accumulate consecutive kills, `yank` / `yankPop`);
//! * an undo stack with upstream's coalescing (consecutive word characters
//!   form one undo unit, whitespace starts a new one);
//! * bracketed paste (`ESC[200~ … ESC[201~`), buffered across chunks, with
//!   line breaks dropped and tabs expanded to four spaces;
//! * every key resolved through the configurable keybindings
//!   ([`get_keybindings`]) — `tui.select.cancel`, `tui.input.submit`,
//!   `tui.editor.*` — never a hard-coded chord.
//!
//! The rendered row is `prompt + text`, with the cluster under the cursor in
//! reverse video (upstream's `renderFakeCursor`) and the rest padded to the
//! row width.

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use unicode_segmentation::UnicodeSegmentation;

use crate::component::Component;
use crate::components::keybindings::get_keybindings;
use crate::components::kill_ring::{KillDirection, KillRing};
use crate::components::undo_stack::UndoStack;
use crate::core::input_parse::{InputEvent, Key, KeyCode};
use crate::core::keys::decode_kitty_printable;
use crate::core::mouse::{MouseButton, MouseEvent, MouseEventResult, MouseEventType};
use crate::utils::styled::{SpanStyle, StyledLine, StyledSpan};
use crate::utils::width::{columns, grapheme_columns, truncate_columns};
use crate::utils::word_navigation::{find_word_backward, find_word_forward};

/// Bracketed-paste start marker.
const PASTE_START: &str = "\u{1b}[200~";
/// Bracketed-paste end marker.
const PASTE_END: &str = "\u{1b}[201~";

/// Callback invoked with the current value (submit).
pub type InputSubmitCallback = Arc<dyn Fn(&str) + Send + Sync>;
/// Callback invoked on cancel.
pub type InputEscapeCallback = Arc<dyn Fn() + Send + Sync>;

/// The last editing action, for kill accumulation, yank-pop and undo
/// coalescing (upstream's `lastAction`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LastAction {
    Kill,
    Yank,
    TypeWord,
}

/// One undo snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
struct InputState {
    value: String,
    cursor: usize,
}

/// Upstream `Input` — a single-line input component.
pub struct InputComponent {
    value: String,
    /// Byte offset into `value`, always on a grapheme boundary.
    cursor: usize,
    prompt: String,
    placeholder: String,
    style: SpanStyle,
    placeholder_style: SpanStyle,
    /// First value column drawn by the last render (mouse mapping).
    rendered_start_column: AtomicUsize,
    /// Whether the host gave this input keyboard focus.
    pub focused: bool,
    paste_buffer: String,
    in_paste: bool,
    kill_ring: KillRing,
    last_action: Option<LastAction>,
    undo_stack: UndoStack<InputState>,
    on_submit: Option<InputSubmitCallback>,
    on_escape: Option<InputEscapeCallback>,
}

impl fmt::Debug for InputComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputComponent")
            .field("value", &self.value)
            .field("cursor", &self.cursor)
            .field("prompt", &self.prompt)
            .field("placeholder", &self.placeholder)
            .field("focused", &self.focused)
            .field("in_paste", &self.in_paste)
            .field("last_action", &self.last_action)
            .finish_non_exhaustive()
    }
}

impl Clone for InputComponent {
    fn clone(&self) -> Self {
        Self {
            value: self.value.clone(),
            cursor: self.cursor,
            prompt: self.prompt.clone(),
            placeholder: self.placeholder.clone(),
            style: self.style,
            placeholder_style: self.placeholder_style,
            rendered_start_column: AtomicUsize::new(
                self.rendered_start_column.load(Ordering::Relaxed),
            ),
            focused: self.focused,
            paste_buffer: self.paste_buffer.clone(),
            in_paste: self.in_paste,
            kill_ring: self.kill_ring.clone(),
            last_action: self.last_action,
            undo_stack: self.undo_stack.clone(),
            on_submit: self.on_submit.clone(),
            on_escape: self.on_escape.clone(),
        }
    }
}

impl InputComponent {
    /// Build an empty input with upstream's default `"> "` prompt.
    pub fn new() -> Self {
        Self {
            value: String::new(),
            cursor: 0,
            prompt: "> ".to_string(),
            placeholder: String::new(),
            style: SpanStyle::PLAIN,
            placeholder_style: SpanStyle::PLAIN,
            rendered_start_column: AtomicUsize::new(0),
            focused: false,
            paste_buffer: String::new(),
            in_paste: false,
            kill_ring: KillRing::new(),
            last_action: None,
            undo_stack: UndoStack::new(),
            on_submit: None,
            on_escape: None,
        }
    }

    /// Build an input with an initial value (cursor at the end).
    pub fn with_value(value: impl Into<String>) -> Self {
        let mut input = Self::new();
        input.value = value.into();
        input.cursor = input.value.len();
        input
    }

    /// Set the prompt drawn before the value (upstream `options.prompt`).
    pub fn with_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.prompt = prompt.into();
        self
    }

    /// Set the placeholder shown while the value is empty.
    pub fn with_placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// Set the style slot of the placeholder (upstream `placeholderStyle`).
    pub fn with_placeholder_style(mut self, style: SpanStyle) -> Self {
        self.placeholder_style = style;
        self
    }

    /// Set the style slot of the value.
    pub fn with_style(mut self, style: SpanStyle) -> Self {
        self.style = style;
        self
    }

    /// Register the submit callback (upstream `onSubmit`).
    pub fn on_submit(mut self, callback: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.on_submit = Some(Arc::new(callback));
        self
    }

    /// Register the cancel callback (upstream `onEscape`).
    pub fn on_escape(mut self, callback: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_escape = Some(Arc::new(callback));
        self
    }

    /// Current value.
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Upstream `getValue`.
    pub fn get_value(&self) -> &str {
        &self.value
    }

    /// Replace the value. Like upstream's `setValue`, the cursor keeps its
    /// position, clamped to the new value (and snapped to a cluster
    /// boundary).
    pub fn set_value(&mut self, value: impl Into<String>) {
        self.value = value.into();
        self.cursor = self.snap(self.cursor.min(self.value.len()));
    }

    /// Cursor as a byte offset into [`InputComponent::value`].
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Move the cursor to byte offset `cursor` (clamped and snapped to the
    /// previous grapheme boundary).
    pub fn set_cursor(&mut self, cursor: usize) {
        self.cursor = self.snap(cursor.min(self.value.len()));
        self.last_action = None;
    }

    /// Insert text at the cursor, as typing it would (undo-coalesced).
    pub fn insert(&mut self, text: &str) {
        self.insert_text(text);
    }

    /// Delete the grapheme cluster before the cursor.
    pub fn backspace(&mut self) {
        self.handle_backspace();
    }

    /// The largest grapheme boundary at or before `offset`.
    fn snap(&self, offset: usize) -> usize {
        let mut last = 0usize;
        for (index, _) in self.value.grapheme_indices(true) {
            if index > offset {
                break;
            }
            last = index;
        }
        if offset >= self.value.len() {
            self.value.len()
        } else {
            last
        }
    }

    /// Byte length of the cluster ending at the cursor.
    fn cluster_before(&self) -> usize {
        self.value[..self.cursor]
            .graphemes(true)
            .next_back()
            .map_or(0, str::len)
    }

    /// Byte length of the cluster starting at the cursor.
    fn cluster_after(&self) -> usize {
        self.value[self.cursor..]
            .graphemes(true)
            .next()
            .map_or(0, str::len)
    }

    /// Feed raw terminal data, upstream's `handleInput(data)`.
    ///
    /// Only the paste framing and CSI-u printable characters are decoded
    /// from bytes here; everything else should arrive as a [`Key`] through
    /// [`Component::handle_input`]. Plain printable text is inserted.
    /// Returns `true` when the data was consumed.
    pub fn handle_data(&mut self, data: &str) -> bool {
        let mut data = data.to_string();
        if let Some(index) = data.find(PASTE_START) {
            self.in_paste = true;
            self.paste_buffer.clear();
            data.replace_range(index..index + PASTE_START.len(), "");
        }
        if self.in_paste {
            self.paste_buffer.push_str(&data);
            if let Some(end) = self.paste_buffer.find(PASTE_END) {
                let content = self.paste_buffer[..end].to_string();
                let remaining = self.paste_buffer[end + PASTE_END.len()..].to_string();
                self.handle_paste_text(&content);
                self.in_paste = false;
                self.paste_buffer.clear();
                if !remaining.is_empty() {
                    self.handle_data(&remaining);
                }
            }
            return true;
        }
        if let Some(printable) = decode_kitty_printable(&data) {
            self.insert_text(&printable);
            return true;
        }
        // Accept printable characters including Unicode, reject C0, DEL and
        // C1 controls (upstream's `hasControlChars` check).
        let has_control = data
            .chars()
            .any(|ch| (ch as u32) < 0x20 || ch == '\u{7f}' || (0x80..=0x9f).contains(&(ch as u32)));
        if data.is_empty() || has_control {
            return false;
        }
        self.insert_text(&data);
        true
    }

    /// Dispatch a key through the keybindings. Returns `true` when consumed.
    fn handle_key(&mut self, key: Key) -> bool {
        let kb = get_keybindings();
        let event = InputEvent::Key(key);
        let m = |id: &str| kb.matches(&event, id);

        if m("tui.select.cancel") {
            if let Some(callback) = &self.on_escape {
                callback();
            }
            return true;
        }
        if m("tui.editor.undo") {
            self.undo();
            return true;
        }
        if m("tui.input.submit") || key.code == KeyCode::Char('\n') {
            if let Some(callback) = &self.on_submit {
                callback(&self.value);
            }
            return true;
        }
        if m("tui.editor.deleteCharBackward") {
            self.handle_backspace();
            return true;
        }
        if m("tui.editor.deleteCharForward") {
            self.handle_forward_delete();
            return true;
        }
        if m("tui.editor.deleteWordBackward") {
            self.delete_word_backwards();
            return true;
        }
        if m("tui.editor.deleteWordForward") {
            self.delete_word_forward();
            return true;
        }
        if m("tui.editor.deleteToLineStart") {
            self.delete_to_line_start();
            return true;
        }
        if m("tui.editor.deleteToLineEnd") {
            self.delete_to_line_end();
            return true;
        }
        if m("tui.editor.yank") {
            self.yank();
            return true;
        }
        if m("tui.editor.yankPop") {
            self.yank_pop();
            return true;
        }
        if m("tui.editor.cursorLeft") {
            self.last_action = None;
            self.cursor -= self.cluster_before();
            return true;
        }
        if m("tui.editor.cursorRight") {
            self.last_action = None;
            self.cursor += self.cluster_after();
            return true;
        }
        if m("tui.editor.cursorLineStart") {
            self.last_action = None;
            self.cursor = 0;
            return true;
        }
        if m("tui.editor.cursorLineEnd") {
            self.last_action = None;
            self.cursor = self.value.len();
            return true;
        }
        if m("tui.editor.cursorWordLeft") {
            self.move_word_backwards();
            return true;
        }
        if m("tui.editor.cursorWordRight") {
            self.move_word_forwards();
            return true;
        }
        if let KeyCode::Char(ch) = key.code {
            let modifiers = key.modifiers;
            if !modifiers.control && !modifiers.alt && !modifiers.meta && !ch.is_control() {
                self.insert_text(ch.encode_utf8(&mut [0; 4]));
                return true;
            }
        }
        false
    }

    fn push_undo(&mut self) {
        self.undo_stack.push(&InputState {
            value: self.value.clone(),
            cursor: self.cursor,
        });
    }

    fn undo(&mut self) {
        if let Some(snapshot) = self.undo_stack.pop() {
            self.value = snapshot.value;
            self.cursor = snapshot.cursor;
            self.last_action = None;
        }
    }

    /// Upstream `insertCharacter`: consecutive word characters coalesce into
    /// one undo unit; whitespace (or any other preceding action) starts one.
    fn insert_text(&mut self, text: &str) {
        let whitespace = text.chars().all(char::is_whitespace);
        if whitespace || self.last_action != Some(LastAction::TypeWord) {
            self.push_undo();
        }
        self.last_action = Some(LastAction::TypeWord);
        self.value.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    fn handle_backspace(&mut self) {
        self.last_action = None;
        if self.cursor > 0 {
            self.push_undo();
            let len = self.cluster_before();
            self.value.replace_range(self.cursor - len..self.cursor, "");
            self.cursor -= len;
        }
    }

    fn handle_forward_delete(&mut self) {
        self.last_action = None;
        if self.cursor < self.value.len() {
            self.push_undo();
            let len = self.cluster_after();
            self.value.replace_range(self.cursor..self.cursor + len, "");
        }
    }

    fn delete_to_line_start(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.push_undo();
        let deleted = self.value[..self.cursor].to_string();
        let accumulate = self.last_action == Some(LastAction::Kill);
        self.kill_ring
            .push(&deleted, KillDirection::Prepend, accumulate);
        self.last_action = Some(LastAction::Kill);
        self.value.replace_range(..self.cursor, "");
        self.cursor = 0;
    }

    fn delete_to_line_end(&mut self) {
        if self.cursor >= self.value.len() {
            return;
        }
        self.push_undo();
        let deleted = self.value[self.cursor..].to_string();
        let accumulate = self.last_action == Some(LastAction::Kill);
        self.kill_ring
            .push(&deleted, KillDirection::Append, accumulate);
        self.last_action = Some(LastAction::Kill);
        self.value.truncate(self.cursor);
    }

    fn delete_word_backwards(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let was_kill = self.last_action == Some(LastAction::Kill);
        self.push_undo();
        let from = find_word_backward(&self.value, self.cursor).min(self.cursor);
        let deleted = self.value[from..self.cursor].to_string();
        self.kill_ring
            .push(&deleted, KillDirection::Prepend, was_kill);
        self.last_action = Some(LastAction::Kill);
        self.value.replace_range(from..self.cursor, "");
        self.cursor = from;
    }

    fn delete_word_forward(&mut self) {
        if self.cursor >= self.value.len() {
            return;
        }
        let was_kill = self.last_action == Some(LastAction::Kill);
        self.push_undo();
        let to = find_word_forward(&self.value, self.cursor).clamp(self.cursor, self.value.len());
        let deleted = self.value[self.cursor..to].to_string();
        self.kill_ring
            .push(&deleted, KillDirection::Append, was_kill);
        self.last_action = Some(LastAction::Kill);
        self.value.replace_range(self.cursor..to, "");
    }

    fn yank(&mut self) {
        let Some(text) = self.kill_ring.peek().map(str::to_string) else {
            return;
        };
        if text.is_empty() {
            return;
        }
        self.push_undo();
        self.value.insert_str(self.cursor, &text);
        self.cursor += text.len();
        self.last_action = Some(LastAction::Yank);
    }

    fn yank_pop(&mut self) {
        if self.last_action != Some(LastAction::Yank) || self.kill_ring.len() <= 1 {
            return;
        }
        self.push_undo();
        // Remove the previously yanked text (still the ring's head).
        let previous = self.kill_ring.peek().unwrap_or("").to_string();
        let start = self.cursor.saturating_sub(previous.len());
        if self.value.is_char_boundary(start) {
            self.value.replace_range(start..self.cursor, "");
            self.cursor = start;
        }
        self.kill_ring.rotate();
        let text = self.kill_ring.peek().unwrap_or("").to_string();
        self.value.insert_str(self.cursor, &text);
        self.cursor += text.len();
        self.last_action = Some(LastAction::Yank);
    }

    fn move_word_backwards(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.last_action = None;
        self.cursor = find_word_backward(&self.value, self.cursor).min(self.value.len());
    }

    fn move_word_forwards(&mut self) {
        if self.cursor >= self.value.len() {
            return;
        }
        self.last_action = None;
        self.cursor = find_word_forward(&self.value, self.cursor).min(self.value.len());
    }

    /// Upstream `handlePaste`: drop line breaks, expand tabs to four spaces,
    /// insert at the cursor as one undo unit.
    fn handle_paste_text(&mut self, pasted: &str) {
        self.last_action = None;
        self.push_undo();
        let clean: String = pasted.replace(['\r', '\n'], "").replace('\t', "    ");
        self.value.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
    }

    /// Upstream `sliceByColumn(value, start, length, strict = true)`: the
    /// clusters that lie entirely inside `[start, start + length)` columns.
    fn slice_columns(text: &str, start: usize, length: usize) -> &str {
        let end = start + length;
        let mut col = 0usize;
        let mut from: Option<usize> = None;
        let mut to = text.len();
        for (index, cluster) in text.grapheme_indices(true) {
            let width = grapheme_columns(cluster);
            if from.is_none() && col >= start {
                from = Some(index);
            }
            if col + width > end {
                to = index;
                break;
            }
            col += width;
        }
        let from = from.unwrap_or(text.len()).min(to);
        &text[from..to]
    }
}

impl Default for InputComponent {
    fn default() -> Self {
        Self::new()
    }
}

impl Component for InputComponent {
    fn render(&self, width: u16) -> Vec<StyledLine> {
        let width = usize::from(width);
        let prompt_width = columns(&self.prompt);
        let available = width.saturating_sub(prompt_width);
        let cursor_style = SpanStyle {
            inverse: true,
            ..self.style
        };
        if available == 0 {
            let prompt = truncate_columns(&self.prompt, width);
            return vec![vec![StyledSpan::new(prompt, SpanStyle::PLAIN)]];
        }

        if self.value.is_empty() && !self.placeholder.is_empty() {
            let placeholder = truncate_columns(&self.placeholder, available);
            let at_cursor = placeholder.graphemes(true).next().unwrap_or(" ");
            let after = &placeholder[at_cursor.len().min(placeholder.len())..];
            let used = grapheme_columns(at_cursor) + columns(after);
            let mut line = vec![
                StyledSpan::new(self.prompt.clone(), SpanStyle::PLAIN),
                StyledSpan::new(
                    at_cursor,
                    SpanStyle {
                        inverse: true,
                        ..self.placeholder_style
                    },
                ),
                StyledSpan::new(after, self.placeholder_style),
            ];
            if available > used {
                line.push(StyledSpan::new(
                    " ".repeat(available - used),
                    SpanStyle::PLAIN,
                ));
            }
            return vec![line];
        }

        let total = columns(&self.value);
        let mut start_col = 0usize;
        let (visible, cursor_in_visible) = if total < available {
            (self.value.as_str(), self.cursor)
        } else {
            // Reserve one column for the cursor when it sits at the end.
            let scroll_width = if self.cursor == self.value.len() {
                available - 1
            } else {
                available
            };
            let cursor_col = columns(&self.value[..self.cursor]);
            if scroll_width > 0 {
                let half = scroll_width / 2;
                start_col = if cursor_col < half {
                    0
                } else if cursor_col > total.saturating_sub(half) {
                    total.saturating_sub(scroll_width)
                } else {
                    cursor_col.saturating_sub(half)
                };
                let visible = Self::slice_columns(&self.value, start_col, scroll_width);
                let before = Self::slice_columns(
                    &self.value,
                    start_col,
                    cursor_col.saturating_sub(start_col),
                );
                (visible, before.len().min(visible.len()))
            } else {
                ("", 0)
            }
        };
        self.rendered_start_column
            .store(start_col, Ordering::Relaxed);

        let before = &visible[..cursor_in_visible];
        let rest = &visible[cursor_in_visible..];
        let at_cursor = rest.graphemes(true).next().unwrap_or(" ");
        let after = rest.get(at_cursor.len().min(rest.len())..).unwrap_or("");
        let at_cursor = if rest.is_empty() { " " } else { at_cursor };
        let used = columns(before) + grapheme_columns(at_cursor) + columns(after);
        let mut line = vec![StyledSpan::new(self.prompt.clone(), SpanStyle::PLAIN)];
        if !before.is_empty() {
            line.push(StyledSpan::new(before, self.style));
        }
        line.push(StyledSpan::new(at_cursor, cursor_style));
        if !after.is_empty() {
            line.push(StyledSpan::new(after, self.style));
        }
        if available > used {
            line.push(StyledSpan::new(
                " ".repeat(available - used),
                SpanStyle::PLAIN,
            ));
        }
        vec![line]
    }

    fn handle_input(&mut self, key: Key) -> bool {
        self.handle_key(key)
    }

    fn handle_input_with_raw(&mut self, key: Key, raw: Option<&str>) -> bool {
        if let Some(raw) = raw {
            // A paste in progress owns every chunk until its end marker, and
            // a CSI-u printable must be decoded from the bytes.
            if self.in_paste || raw.contains(PASTE_START) {
                return self.handle_data(raw);
            }
            if let Some(printable) = decode_kitty_printable(raw) {
                if self.handle_key(key) {
                    return true;
                }
                self.insert_text(&printable);
                return true;
            }
        }
        self.handle_key(key)
    }

    fn handle_paste(&mut self, text: &str) -> bool {
        if text.contains(PASTE_START) {
            self.handle_data(text)
        } else {
            self.handle_paste_text(text);
            true
        }
    }

    fn handle_mouse(&mut self, event: &MouseEvent) -> Option<MouseEventResult> {
        if event.event_type != MouseEventType::Press
            || event.button != MouseButton::Left
            || event.y != 0
        {
            return None;
        }
        let visible_column = usize::from(event.x).saturating_sub(columns(&self.prompt));
        let target = self.rendered_start_column.load(Ordering::Relaxed) + visible_column;
        let mut col = 0usize;
        self.cursor = self.value.len();
        for (index, cluster) in self.value.grapheme_indices(true) {
            let next = col + grapheme_columns(cluster);
            if target < next {
                self.cursor = index;
                break;
            }
            col = next;
        }
        self.last_action = None;
        Some(MouseEventResult {
            handled: true,
            focus: true,
            ..MouseEventResult::handled()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::input_parse::KeyModifiers;
    use crate::utils::styled::plain_text;

    fn key(code: KeyCode) -> Key {
        Key::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn empty_input_renders_prompt_and_placeholder() {
        let input = InputComponent::new().with_placeholder("type here");
        let lines = input.render(40);
        assert!(plain_text(&lines[0]).starts_with("> type here"));
    }

    #[test]
    fn value_replaces_placeholder() {
        let input = InputComponent::with_value("hello");
        let lines = input.render(40);
        assert!(plain_text(&lines[0]).starts_with("> hello"));
    }

    #[test]
    fn insert_and_backspace() {
        let mut input = InputComponent::new();
        input.insert("hi");
        assert_eq!(input.value(), "hi");
        assert_eq!(input.cursor(), 2);
        input.backspace();
        assert_eq!(input.value(), "h");
        assert_eq!(input.cursor(), 1);
    }

    #[test]
    fn backspace_removes_a_whole_grapheme_cluster() {
        let mut input = InputComponent::with_value("a\u{1f44d}\u{1f3fd}");
        input.backspace();
        assert_eq!(input.value(), "a");
    }

    #[test]
    fn typing_paste_and_cursor_keys() {
        let mut input = InputComponent::new();
        for ch in "ab".chars() {
            assert!(input.handle_input(key(KeyCode::Char(ch))));
        }
        assert!(input.handle_input(key(KeyCode::Left)));
        assert_eq!(input.cursor(), 1);
        assert!(input.handle_data("\u{1b}[200~x\ny\u{1b}[201~"));
        assert_eq!(input.value(), "axyb");
    }

    #[test]
    fn long_values_scroll_to_keep_the_cursor_visible() {
        let input = InputComponent::with_value("0123456789abcdefghij");
        let text = plain_text(&input.render(12)[0]);
        assert_eq!(columns(&text), 12);
        assert!(text.contains('j'));
    }
}
