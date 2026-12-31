//! Phase 18 / P18.4 — `Composer` integration tests.
//!
//! Drives `Composer` through `handle_key` (the path App will use),
//! asserts on the public surface (`text()`, `placeholder()`, etc.),
//! and verifies a sample render to `Buffer` does not panic on a
//! 3×10 empty rect.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use pi_tui::components::composer::{Composer, ComposerOutcome, HistoryEntry};
use pi_tui::theme::{builtin_theme, ColorMode, Theme};

fn test_theme() -> Theme {
    builtin_theme("dark", ColorMode::TrueColor).expect("dark theme")
}

fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
    KeyEvent {
        code,
        modifiers: mods,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    }
}

#[test]
fn submit_then_clear_round_trip() {
    let mut c = Composer::new(&test_theme());
    c.set_text("first message");
    let outcome = c.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(outcome, ComposerOutcome::Submit("first message".into()));
    c.clear();
    assert!(c.is_empty());
    assert!(!c.is_bash_mode());
}

#[test]
fn bash_mode_round_trip() {
    let mut c = Composer::new(&test_theme());
    c.set_text("!pwd");
    assert!(c.is_bash_mode());
    // Enter without shift triggers BashSubmit with payload (no `!`).
    let outcome = c.handle_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(outcome, ComposerOutcome::BashSubmit("pwd".into()));
}

#[test]
fn history_push_and_walk() {
    let mut c = Composer::new(&test_theme());
    c.push_history(HistoryEntry {
        text: "alpha".into(),
    });
    c.push_history(HistoryEntry {
        text: "beta".into(),
    });
    assert_eq!(c.history_len(), 2);

    assert!(c.history_prev()); // → "beta"
    assert_eq!(c.text(), "beta");
    // A plain history walk (Up/Down) is not a reverse search. `Ctrl+R`
    // owns `history_search_active`; conflating the two is what made this
    // assertion stale.
    assert!(!c.history_search_active());

    assert!(c.history_next()); // restore draft
    assert_eq!(c.text(), "");
    assert!(!c.history_search_active());
}

#[test]
fn render_to_buffer_does_not_panic() {
    let mut c = Composer::new(&test_theme());
    c.set_placeholder("Type here…");
    let mut buf = Buffer::empty(Rect::new(0, 0, 30, 5));
    c.render_to_buffer(&mut buf, Rect::new(0, 0, 30, 5));
}

#[test]
fn printable_text_renders_to_buffer() {
    let mut c = Composer::new(&test_theme());
    c.set_text("hello world");
    let mut buf = Buffer::empty(Rect::new(0, 0, 30, 5));
    c.render_to_buffer(&mut buf, Rect::new(0, 0, 30, 5));
    // The first cell should contain 'h'.
    let cell = &buf[(0, 0)];
    assert_eq!(cell.symbol(), "h");
}

#[test]
fn bridge_mut_borrows_underlying_bridge() {
    use ratatui_textarea::WrapMode;
    let mut c = Composer::new(&test_theme());
    c.bridge_mut().set_wrap_mode(WrapMode::Glyph);
    c.bridge_mut().set_tab_length(4);
    assert_eq!(c.bridge().inner().tab_length(), 4);
}

#[test]
fn is_bash_mode_starts_false() {
    let c = Composer::new(&test_theme());
    assert!(!c.is_bash_mode());
    assert!(c.is_empty());
}
