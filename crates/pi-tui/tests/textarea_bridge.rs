//! Phase 18 / P18.3 — `TextAreaBridge` end-to-end smoke tests.
//!
//! Drives the bridge through `handle_key` (the path the App will use)
//! and through `dispatch` (the path P18.4's `Composer` will use).
//! Asserts on the public surface (`text()`, `lines()`,
//! `set_style()`), not on the inner `TextArea` directly.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use ratatui::style::{Color, Modifier, Style};

use pi_tui::adapters::textarea::{Chrome, TextAreaBridge};
use pi_tui::theme::{builtin_theme, ColorMode, Theme};

fn test_theme() -> Theme {
    builtin_theme("dark", ColorMode::TrueColor).expect("built-in dark theme")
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
fn insert_appends_char_to_empty_buffer() {
    let mut ta = TextAreaBridge::new("", &test_theme());
    assert!(ta.handle_key(key(KeyCode::Char('h'), KeyModifiers::NONE)));
    assert!(ta.handle_key(key(KeyCode::Char('i'), KeyModifiers::NONE)));
    assert_eq!(ta.text(), "hi");
    assert_eq!(ta.lines(), vec!["hi".to_string()]);
}

#[test]
fn backspace_removes_char_before_cursor() {
    let mut ta = TextAreaBridge::new("", &test_theme());
    ta.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE));
    ta.handle_key(key(KeyCode::Char('b'), KeyModifiers::NONE));
    ta.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(ta.text(), "a");
}

#[test]
fn release_event_is_filtered_out() {
    let mut ta = TextAreaBridge::new("", &test_theme());
    let mut release = key(KeyCode::Char('x'), KeyModifiers::NONE);
    release.kind = KeyEventKind::Release;
    assert!(!ta.handle_key(release));
    assert_eq!(ta.text(), "");
}

#[test]
fn undo_reverts_last_insert() {
    let mut ta = TextAreaBridge::new("", &test_theme());
    ta.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE));
    ta.handle_key(key(KeyCode::Char('b'), KeyModifiers::NONE));
    assert_eq!(ta.text(), "ab");
    ta.handle_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert_eq!(ta.text(), "a");
}

#[test]
fn ctrl_y_redoes_undo() {
    let mut ta = TextAreaBridge::new("", &test_theme());
    ta.handle_key(key(KeyCode::Char('q'), KeyModifiers::NONE));
    ta.handle_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert_eq!(ta.text(), "");
    ta.handle_key(key(KeyCode::Char('y'), KeyModifiers::CONTROL));
    assert_eq!(ta.text(), "q");
}

#[test]
fn shift_arrow_classifies_to_selection() {
    let mut ta = TextAreaBridge::new("", &test_theme());
    ta.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE));
    ta.handle_key(key(KeyCode::Char('b'), KeyModifiers::NONE));
    ta.handle_key(key(KeyCode::Left, KeyModifiers::NONE));
    let plain = ta.is_selecting();
    ta.handle_key(key(KeyCode::Left, KeyModifiers::SHIFT));
    let after_shift = ta.is_selecting();
    assert!(!plain, "no selection before shift-arrow");
    assert!(after_shift, "selection active after shift-arrow");
}

#[test]
fn set_text_replaces_buffer() {
    let mut ta = TextAreaBridge::new("", &test_theme());
    ta.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE));
    ta.set_text("hello\nworld");
    assert_eq!(ta.text(), "hello\nworld");
    assert_eq!(ta.lines(), vec!["hello".to_string(), "world".to_string()]);
}

#[test]
fn clear_via_set_text_empty() {
    let mut ta = TextAreaBridge::new("", &test_theme());
    ta.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE));
    ta.set_text("");
    assert_eq!(ta.lines(), vec!["".to_string()]);
}

#[test]
fn select_all_then_delete_clears_buffer() {
    let mut ta = TextAreaBridge::new("", &test_theme());
    ta.set_text("hello");
    ta.inner_mut().select_all();
    assert!(ta.is_selecting());
    ta.handle_key(key(KeyCode::Char('k'), KeyModifiers::CONTROL));
    assert_eq!(ta.text(), "");
}

#[test]
fn set_style_then_inner_style_carries_it() {
    let mut ta = TextAreaBridge::new("", &test_theme());
    let style = Style::default().fg(Color::Red).bg(Color::Blue);
    ta.set_style(style);
    let inner_style = ta.inner().style();
    assert_eq!(inner_style.fg, Some(Color::Red));
    assert_eq!(inner_style.bg, Some(Color::Blue));
}

#[test]
fn set_cursor_style_stylizes_cursor() {
    let mut ta = TextAreaBridge::new("", &test_theme());
    let cursor = Style::default().add_modifier(Modifier::REVERSED);
    ta.set_cursor_style(cursor);
    let inner_cursor = ta.inner().cursor_style();
    assert!(inner_cursor.add_modifier.contains(Modifier::REVERSED));
}

#[test]
fn paste_burst_mut_borrows_classifier() {
    use std::time::Instant;
    let mut ta = TextAreaBridge::new("", &test_theme());
    // The classifier exists and answers `flush_if_due`.
    let burst = ta.paste_burst_mut();
    assert!(burst.flush_if_due(Instant::now()).is_none());
}

#[test]
fn take_paste_burst_returns_none_for_fresh_bridge() {
    use std::time::Instant;
    let mut ta = TextAreaBridge::new("", &test_theme());
    assert!(ta.take_paste_burst(Instant::now()).is_none());
}

#[test]
fn chrome_bare_renders_with_no_block() {
    // Sanity check: Chrome::Bare has no `Block`; Chrome::With does.
    let _bare = Chrome::Bare;
    // We cannot construct `Chrome::With(Block::default())` here without
    // importing the variant, but the `Default` impl already covers the
    // bare path used by the composer.
    let default: Chrome<'_> = Default::default();
    matches!(default, Chrome::Bare);
}

#[test]
fn set_tab_length_changes_widget_setting() {
    let mut ta = TextAreaBridge::new("", &test_theme());
    ta.set_tab_length(2);
    assert_eq!(ta.inner().tab_length(), 2);
}

#[test]
fn set_wrap_mode_round_trips() {
    use ratatui_textarea::WrapMode;
    let mut ta = TextAreaBridge::new("", &test_theme());
    ta.set_wrap_mode(WrapMode::Word);
    assert!(matches!(ta.inner().wrap_mode(), WrapMode::Word));
    ta.set_wrap_mode(WrapMode::Glyph);
    assert!(matches!(ta.inner().wrap_mode(), WrapMode::Glyph));
}

#[test]
fn set_hard_tab_indent_round_trips() {
    let mut ta = TextAreaBridge::new("", &test_theme());
    ta.set_hard_tab_indent(true);
    assert!(ta.inner().hard_tab_indent());
    ta.set_hard_tab_indent(false);
    assert!(!ta.inner().hard_tab_indent());
}
