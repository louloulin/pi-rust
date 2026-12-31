//! Phase 18 / P18.3 — pure-action keymap for the composer adapter.
//!
//! Every key the textarea cares about is reduced to a flat enum
//! variant. `classify` is the only place we look at
//! `crossterm::event::KeyEvent` shape. P18.4's `Composer::dispatch`
//! switches on the result; tests assert on the variant directly,
//! without touching crossterm internals.
//!
//! Mirrors Martty `src/input/keymap.rs:13-85` — single `match` table,
//! no vim/slash/drag hit-testing (pi-rust does not need those).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// High-level composer action. Adding a new variant is a deliberate
/// act — every dispatch site must handle it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextAreaAction {
    /// Insert a single character.
    Insert(char),
    /// Insert a string verbatim (paste-burst or completion accept).
    InsertString(String),
    /// Insert a newline. `Submit` lives outside the adapter — that is
    /// the composer's concern, not the widget's.
    Newline,
    /// Delete the character under the cursor (`Delete` key).
    DeleteForward,
    /// Delete the character before the cursor (`Backspace`).
    Backspace,
    /// Delete from cursor to start of word (`Ctrl+W`, `Ctrl+Backspace`).
    DeleteWord,
    /// Delete from cursor to start of next word (`Alt+D`).
    DeleteNextWord,
    /// Delete from cursor to start of line (`Ctrl+U`).
    DeleteLine,
    /// Delete from cursor to end of line (`Ctrl+K`).
    DeleteLineEnd,
    /// Undo (`Ctrl+Z`).
    Undo,
    /// Redo (`Ctrl+Y` / `Ctrl+Shift+Z`).
    Redo,
    /// Plain cursor moves.
    MoveLeft,
    /// Plain cursor moves.
    MoveRight,
    /// Plain cursor moves.
    MoveUp,
    /// Plain cursor moves.
    MoveDown,
    /// Jump to the start of the current line (`Home` / `Ctrl+A`).
    MoveLineStart,
    /// Jump to the end of the current line (`End` / `Ctrl+E`).
    MoveLineEnd,
    /// Selection-extending cursor moves.
    SelectLeft,
    /// Selection-extending cursor moves.
    SelectRight,
    /// Selection-extending cursor moves.
    SelectUp,
    /// Selection-extending cursor moves.
    SelectDown,
    /// `Ctrl+X` — cut selection.
    Cut,
    /// `Ctrl+C` — copy selection.
    Copy,
    /// `Ctrl+V` — paste.
    Paste,
    /// `Ctrl+L` — select all (matches TS pi-tui behaviour).
    SelectAll,
    /// Scroll the textarea viewport one page at a time.
    PageUp,
    /// Scroll the textarea viewport one page at a time.
    PageDown,
}

/// Map a `KeyEvent` to a `TextAreaAction`. Returns `None` for events
/// the adapter does not own — modifier-only events, function keys
/// reserved for the parent `App`, etc.
///
/// Modifiers are intentionally *sticky* across variants — a `Ctrl+A`
/// is still a `MoveLineStart` (or `SelectAll` depending on the
/// platform convention; we follow the TS pi-tui default of plain
/// `Home`/`End` for `MoveLineStart`/`MoveLineEnd`).
pub fn classify(key: KeyEvent) -> Option<TextAreaAction> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);

    // Plain printable keys first — fast path.
    if !ctrl && !alt {
        if let KeyCode::Char(c) = key.code {
            // Tab is not a printable here; Enter is a `Newline`.
            return Some(if shift {
                TextAreaAction::Insert(c.to_ascii_uppercase())
            } else {
                TextAreaAction::Insert(c)
            });
        }
    }

    match key.code {
        KeyCode::Enter => Some(TextAreaAction::Newline),
        KeyCode::Backspace => {
            if ctrl || alt {
                Some(TextAreaAction::DeleteWord)
            } else {
                Some(TextAreaAction::Backspace)
            }
        }
        KeyCode::Delete => Some(TextAreaAction::DeleteForward),
        KeyCode::Left => Some(if shift {
            TextAreaAction::SelectLeft
        } else {
            TextAreaAction::MoveLeft
        }),
        KeyCode::Right => Some(if shift {
            TextAreaAction::SelectRight
        } else {
            TextAreaAction::MoveRight
        }),
        KeyCode::Up => Some(if shift {
            TextAreaAction::SelectUp
        } else {
            TextAreaAction::MoveUp
        }),
        KeyCode::Down => Some(if shift {
            TextAreaAction::SelectDown
        } else {
            TextAreaAction::MoveDown
        }),
        KeyCode::Home => Some(TextAreaAction::MoveLineStart),
        KeyCode::End => Some(TextAreaAction::MoveLineEnd),
        KeyCode::PageUp => Some(TextAreaAction::PageUp),
        KeyCode::PageDown => Some(TextAreaAction::PageDown),
        KeyCode::Char(c) if ctrl => match c.to_ascii_ascii_case() {
            'a' => Some(TextAreaAction::SelectAll),
            'c' => Some(TextAreaAction::Copy),
            'v' => Some(TextAreaAction::Paste),
            'x' => Some(TextAreaAction::Cut),
            'z' if shift => Some(TextAreaAction::Redo),
            'z' => Some(TextAreaAction::Undo),
            'y' => Some(TextAreaAction::Redo),
            'u' => Some(TextAreaAction::DeleteLine),
            'k' => Some(TextAreaAction::DeleteLineEnd),
            'w' => Some(TextAreaAction::DeleteWord),
            'l' => Some(TextAreaAction::SelectAll),
            'd' if alt => Some(TextAreaAction::DeleteNextWord),
            'b' if alt => Some(TextAreaAction::MoveLeft),
            'f' if alt => Some(TextAreaAction::MoveRight),
            _ => None,
        },
        _ => None,
    }
}

/// Helper: case-insensitive ASCII compare (`'A'..='Z'` ↔ `'a'..='z'`).
trait AsciiAsciiCase {
    fn to_ascii_ascii_case(self) -> char;
}

impl AsciiAsciiCase for char {
    fn to_ascii_ascii_case(self) -> char {
        self.to_ascii_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

    fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: mods,
            kind: KeyEventKind::Press,
            state: crossterm::event::KeyEventState::NONE,
        }
    }

    #[test]
    fn printable_classifies_to_insert() {
        let k = key(KeyCode::Char('a'), KeyModifiers::NONE);
        assert_eq!(classify(k), Some(TextAreaAction::Insert('a')));
    }

    #[test]
    fn shift_uppercases_insert() {
        let k = key(KeyCode::Char('a'), KeyModifiers::SHIFT);
        assert_eq!(classify(k), Some(TextAreaAction::Insert('A')));
    }

    #[test]
    fn enter_classifies_to_newline() {
        let k = key(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(classify(k), Some(TextAreaAction::Newline));
    }

    #[test]
    fn backspace_plain_vs_word() {
        let plain = key(KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(classify(plain), Some(TextAreaAction::Backspace));
        let word = key(KeyCode::Backspace, KeyModifiers::CONTROL);
        assert_eq!(classify(word), Some(TextAreaAction::DeleteWord));
    }

    #[test]
    fn ctrl_z_y_classify_undo_redo() {
        assert_eq!(
            classify(key(KeyCode::Char('z'), KeyModifiers::CONTROL)),
            Some(TextAreaAction::Undo)
        );
        assert_eq!(
            classify(key(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            Some(TextAreaAction::Redo)
        );
        assert_eq!(
            classify(key(
                KeyCode::Char('z'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT
            )),
            Some(TextAreaAction::Redo)
        );
    }

    #[test]
    fn shift_arrow_classifies_to_select() {
        assert_eq!(
            classify(key(KeyCode::Left, KeyModifiers::SHIFT)),
            Some(TextAreaAction::SelectLeft)
        );
        assert_eq!(
            classify(key(KeyCode::Right, KeyModifiers::SHIFT)),
            Some(TextAreaAction::SelectRight)
        );
    }
}
