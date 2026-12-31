//! Phase 18 / P18.4b — App-level keymap for the composer surface.
//!
//! Wraps [`crate::adapters::textarea_action::TextAreaAction`] with the
//! App-level actions that pi-tui (and not the underlying textarea
//! widget) cares about:
//!
//! - `Submit` / `BashSubmit` — Enter, routed by the App
//! - `Cancel` / `Interrupt` / `Eof` — control-plane signals
//! - `SlashMenuUp` / `SlashMenuDown` / `SlashMenuSelect` / `SlashMenuClose`
//! - `HistoryPrev` / `HistoryNext` — Ctrl+Up / Ctrl+Down
//! - `AutocompleteTrigger` — `@` / `/` activation
//!
//! Mirrors Martty `src/input/keymap.rs:13-85` — single `match` table,
//! delegate to `TextAreaAction::classify` for everything that is the
//! widget's concern. P18.4c's `App::handle_key` switches on the result
//! without ever looking at `KeyEvent` directly.
//!
//! Reference (legacy): `crates/pi-tui/src/components/prompt.rs:29-40`
//! (PromptAction) and `crates/pi-tui/src/components/editor.rs:352-363`
//! (EditorAction) — same 5-variant surface, expanded here.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

pub use crate::adapters::textarea_action::{classify as classify_textarea, TextAreaAction};

/// App-level action. The first variant delegates to the textarea
/// widget; the rest are pi-tui's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppAction {
    /// Delegate to the underlying textarea widget.
    TextArea(TextAreaAction),
    /// Submit the current buffer (Enter, non-empty, not in bash mode).
    Submit,
    /// Submit the current buffer as a bash command (Enter, `!` prefix).
    BashSubmit(String),
    /// Cancel the current modal / popover.
    Cancel,
    /// Interrupt the current operation (Ctrl+C).
    Interrupt,
    /// EOF / exit on an empty buffer (Ctrl+D).
    Eof,
    /// Open / focus the slash-menu popover.
    SlashMenuOpen,
    /// Move selection up in the slash menu.
    SlashMenuUp,
    /// Move selection down in the slash menu.
    SlashMenuDown,
    /// Accept the highlighted slash-menu entry.
    SlashMenuSelect,
    /// Close the slash menu without selecting.
    SlashMenuClose,
    /// Walk one step back in composer history.
    HistoryPrev,
    /// Walk one step forward in composer history.
    HistoryNext,
    /// Trigger file / command autocomplete popover (`@` / `/`).
    AutocompleteTrigger,
    /// No action — the App should still redraw, but no logic fired.
    Noop,
}

/// App-level keymap context. Holds nothing today; the parameter is
/// reserved for future per-mode flags (e.g. read-only buffers,
/// insert-mode vim, modal vs free text).
#[derive(Debug, Clone, Copy, Default)]
pub struct KeymapCtx {
    /// `true` if a slash-menu popover is currently open.
    pub slash_menu_open: bool,
    /// `true` if an autocomplete popover is currently open.
    pub autocomplete_open: bool,
}

/// Classify a `KeyEvent` against the App-level keymap. Returns
/// `Some(AppAction)` for keys the App or composer own, `None` for
/// modifier-only events / keys reserved for the parent driver.
///
/// Modifiers are sticky across variants — `Ctrl+C` is `Interrupt`
/// even though `C` alone would be `TextArea(Insert('c'))`.
pub fn classify(key: KeyEvent, ctx: KeymapCtx) -> Option<AppAction> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);

    // App-level signal keys first — short-circuit before
    // textarea classification.
    if let KeyCode::Char(c) = key.code {
        if ctrl {
            return match c.to_ascii_lowercase() {
                'c' => Some(AppAction::Interrupt),
                'd' => Some(AppAction::Eof),
                'p' if alt => Some(AppAction::HistoryPrev),
                'n' if alt => Some(AppAction::HistoryNext),
                _ => classify_textarea(key).map(AppAction::TextArea),
            };
        }
    }

    if let KeyCode::Esc = key.code {
        if ctx.slash_menu_open {
            return Some(AppAction::SlashMenuClose);
        }
        if ctx.autocomplete_open {
            return Some(AppAction::Cancel);
        }
    }

    // Up / Down without shift — slash menu navigation when open.
    if !shift {
        match key.code {
            KeyCode::Up if ctx.slash_menu_open => return Some(AppAction::SlashMenuUp),
            KeyCode::Down if ctx.slash_menu_open => return Some(AppAction::SlashMenuDown),
            _ => {}
        }
    }

    // Tab / Shift+Tab — slash menu select / cycle when open.
    if ctx.slash_menu_open {
        if let KeyCode::Tab = key.code {
            return Some(if shift {
                AppAction::SlashMenuUp
            } else {
                AppAction::SlashMenuSelect
            });
        }
    }

    // Ctrl+Up / Ctrl+Down — history walk.
    if ctrl {
        match key.code {
            KeyCode::Up => return Some(AppAction::HistoryPrev),
            KeyCode::Down => return Some(AppAction::HistoryNext),
            _ => {}
        }
    }

    // `@` and `/` — autocomplete triggers. We do NOT consume the key
    // (the textarea still needs to see it as an insertion); we just
    // signal the App to open a popover. The App's handle_key will
    // forward the key to the composer after firing the popover.
    if let KeyCode::Char(c) = key.code {
        if !ctrl && !alt && matches!(c, '@' | '/') && c == '/' {
            // `/` opens the slash menu, but only at the start of the
            // buffer (the App checks position); we always signal so
            // the App can decide.
            return Some(AppAction::SlashMenuOpen);
        }
        if !ctrl && !alt && c == '@' {
            return Some(AppAction::AutocompleteTrigger);
        }
    }

    // Everything else — let the textarea widget decide.
    classify_textarea(key).map(AppAction::TextArea)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyEvent, KeyEventKind, KeyEventState};

    fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: mods,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    #[test]
    fn ctrl_c_is_interrupt() {
        let k = key(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(
            classify(k, KeymapCtx::default()),
            Some(AppAction::Interrupt)
        );
    }

    #[test]
    fn ctrl_d_is_eof() {
        let k = key(KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(classify(k, KeymapCtx::default()), Some(AppAction::Eof));
    }

    #[test]
    fn printable_delegates_to_textarea() {
        let k = key(KeyCode::Char('a'), KeyModifiers::NONE);
        let ctx = KeymapCtx::default();
        match classify(k, ctx) {
            Some(AppAction::TextArea(TextAreaAction::Insert('a'))) => {}
            other => panic!("expected TextArea(Insert('a')), got {other:?}"),
        }
    }

    #[test]
    fn ctrl_up_is_history_prev() {
        let k = key(KeyCode::Up, KeyModifiers::CONTROL);
        assert_eq!(
            classify(k, KeymapCtx::default()),
            Some(AppAction::HistoryPrev)
        );
    }

    #[test]
    fn ctrl_down_is_history_next() {
        let k = key(KeyCode::Down, KeyModifiers::CONTROL);
        assert_eq!(
            classify(k, KeymapCtx::default()),
            Some(AppAction::HistoryNext)
        );
    }

    #[test]
    fn esc_with_slash_menu_open_closes_it() {
        let ctx = KeymapCtx {
            slash_menu_open: true,
            ..Default::default()
        };
        let k = key(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(classify(k, ctx), Some(AppAction::SlashMenuClose));
    }

    #[test]
    fn esc_without_overlays_is_not_classified() {
        // Esc with no overlay open is the parent driver's concern
        // (the App decides whether to cancel a notification, clear a
        // toast, etc.); the keymap returns None and the driver gets
        // the raw KeyEvent.
        let k = key(KeyCode::Esc, KeyModifiers::NONE);
        assert_eq!(classify(k, KeymapCtx::default()), None);
    }

    #[test]
    fn up_arrow_with_slash_menu_open_routes_to_menu_up() {
        let ctx = KeymapCtx {
            slash_menu_open: true,
            ..Default::default()
        };
        let k = key(KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(classify(k, ctx), Some(AppAction::SlashMenuUp));
    }

    #[test]
    fn tab_with_slash_menu_open_selects() {
        let ctx = KeymapCtx {
            slash_menu_open: true,
            ..Default::default()
        };
        let k = key(KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(classify(k, ctx), Some(AppAction::SlashMenuSelect));
    }

    #[test]
    fn shift_tab_with_slash_menu_open_cycles_up() {
        let ctx = KeymapCtx {
            slash_menu_open: true,
            ..Default::default()
        };
        let k = key(KeyCode::Tab, KeyModifiers::SHIFT);
        assert_eq!(classify(k, ctx), Some(AppAction::SlashMenuUp));
    }

    #[test]
    fn slash_opens_menu() {
        let k = key(KeyCode::Char('/'), KeyModifiers::NONE);
        assert_eq!(
            classify(k, KeymapCtx::default()),
            Some(AppAction::SlashMenuOpen)
        );
    }

    #[test]
    fn at_sign_triggers_autocomplete() {
        let k = key(KeyCode::Char('@'), KeyModifiers::NONE);
        assert_eq!(
            classify(k, KeymapCtx::default()),
            Some(AppAction::AutocompleteTrigger)
        );
    }
}
