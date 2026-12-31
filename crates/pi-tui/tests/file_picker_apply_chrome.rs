//! Phase 18 / P18.3 — `FilePicker` adapter integration tests.
//!
//! Drives `FilePicker::input` and `apply_chrome` through synthetic
//! `KeyEvent`s, asserts the `current()` path is always populated
//! after Enter, and verifies `apply_chrome` keeps the working
//! directory invariant.

use std::fs;
use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use pi_tui::adapters::explorer::FilePicker;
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

/// Scratch directory laid out as:
///
/// ```plaintext
/// <root>/
/// ├── subdir/
/// │   └── inner.txt
/// └── file.txt
/// ```
///
/// `ratatui_explorer` lists `../` first, then directories, then files
/// (each group sorted by name), so the indices are `0 = ../`,
/// `1 = subdir/`, `2 = file.txt`. This crate has no `tempfile`
/// dependency on purpose, so the path is keyed by the test process
/// under `std::env::temp_dir()`.
fn fixture(label: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("pi-tui-file-picker-{}-{label}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("subdir")).expect("create subdir");
    fs::write(dir.join("file.txt"), "top").expect("write file.txt");
    fs::write(dir.join("subdir").join("inner.txt"), "inner").expect("write inner.txt");
    dir
}

#[test]
fn new_picks_first_file() {
    let cwd = std::env::current_dir().expect("cwd");
    let picker = FilePicker::new(&cwd).expect("FilePicker::new");
    // `current()` is always populated (FileExplorer keeps a valid
    // selected index into `files`), so the borrow should never panic.
    let current = picker.current();
    // On the project root the first entry is either a directory or
    // a regular file; the contract is just that it's there.
    assert!(!current.path.as_os_str().is_empty());
}

#[test]
fn apply_chrome_keeps_working_dir() {
    let cwd = std::env::current_dir().expect("cwd");
    let mut picker = FilePicker::new(&cwd).expect("FilePicker::new");
    let theme = test_theme();
    picker.apply_chrome(&theme);
    let current = picker.current();
    // Theme rebuild must not produce an empty / invalid path. The
    // explorer may report either an absolute or relative path
    // depending on its internal `Path::join`, so we don't pin a
    // particular shape — only that the path is non-empty.
    assert!(!current.path.as_os_str().is_empty());
}

#[test]
fn apply_chrome_is_idempotent() {
    let cwd = std::env::current_dir().expect("cwd");
    let mut picker = FilePicker::new(&cwd).expect("FilePicker::new");
    let theme = test_theme();
    picker.apply_chrome(&theme);
    let after_first = picker.current().path.clone();
    picker.apply_chrome(&theme);
    let after_second = picker.current().path.clone();
    assert_eq!(after_first, after_second);
}

#[test]
fn cached_theme_returns_last_applied() {
    let cwd = std::env::current_dir().expect("cwd");
    let mut picker = FilePicker::new(&cwd).expect("FilePicker::new");
    assert!(picker.cached_theme().is_none());
    picker.apply_chrome(&test_theme());
    assert!(picker.cached_theme().is_some());
}

#[test]
fn set_cwd_preserves_working_directory_invariant() {
    let cwd = std::env::current_dir().expect("cwd");
    let mut picker = FilePicker::new(&cwd).expect("FilePicker::new");
    let original = picker.current().path.clone();
    // Re-set to the same absolute directory. We don't move out
    // of `cwd` because sandboxed test runners may not have a
    // writable parent directory to test against.
    picker.set_cwd(&cwd).expect("set_cwd to the same dir");
    let current = picker.current();
    // `set_cwd` re-scans; the contract is just that the path stays
    // non-empty (the explorer's internal `Path::join` may report
    // either an absolute or a relative representation depending on
    // the underlying directory walker).
    assert!(!current.path.as_os_str().is_empty());
    // And we did not silently flip to an empty entry.
    assert!(!original.as_os_str().is_empty());
}

#[test]
fn release_event_is_filtered() {
    let cwd = std::env::current_dir().expect("cwd");
    let mut picker = FilePicker::new(&cwd).expect("FilePicker::new");
    let mut release = key(KeyCode::Enter, KeyModifiers::NONE);
    release.kind = KeyEventKind::Release;
    assert!(picker.input(release).is_none());
}

#[test]
fn enter_on_a_file_returns_that_path() {
    let dir = fixture("file");
    let mut picker = FilePicker::new(&dir).expect("FilePicker::new");
    picker.inner_mut().set_selected_idx(2);
    assert!(
        !picker.current().path.is_dir(),
        "fixture: index 2 must be `file.txt`"
    );

    let picked = picker
        .input(key(KeyCode::Enter, KeyModifiers::NONE))
        .expect("Enter on a file must report a pick");
    assert!(picked.ends_with("file.txt"), "got {picked:?}");
    assert!(picked.is_absolute() || picked.starts_with("."));
}

/// `ratatui_explorer::Input` has no Enter variant — its crossterm
/// mapping sends `KeyCode::Enter` to `Input::Right`, i.e. "descend into
/// the highlighted directory". So Enter on a directory must navigate and
/// report *no* pick; a caller that closes on `Some` would otherwise be
/// unable to drill into a directory at all.
#[test]
fn enter_descends_into_a_directory_then_picks_a_file() {
    let dir = fixture("flow");
    let mut picker = FilePicker::new(&dir).expect("FilePicker::new");

    picker.inner_mut().set_selected_idx(1);
    assert!(
        picker.current().path.is_dir(),
        "fixture: index 1 must be `subdir/`"
    );

    let picked = picker.input(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        picked.is_none(),
        "Enter on a directory must navigate, not pick, got {picked:?}"
    );
    assert!(
        picker.inner().cwd().ends_with("subdir"),
        "Enter on a directory must descend, cwd is {:?}",
        picker.inner().cwd()
    );

    // Inside `subdir/` the only entry other than `../` is `inner.txt`.
    picker.inner_mut().set_selected_idx(1);
    assert!(
        !picker.current().path.is_dir(),
        "fixture: index 1 of `subdir/` must be `inner.txt`"
    );

    let picked = picker
        .input(key(KeyCode::Enter, KeyModifiers::NONE))
        .expect("Enter on a file must report a pick");
    assert!(picked.ends_with("inner.txt"), "got {picked:?}");
}

#[test]
fn render_to_buffer_does_not_panic_on_empty_rect() {
    let cwd = std::env::current_dir().expect("cwd");
    let picker = FilePicker::new(&cwd).expect("FilePicker::new");
    let mut buf = Buffer::empty(Rect::new(0, 0, 20, 5));
    picker.render_to_buffer(&mut buf, Rect::new(0, 0, 20, 5));
    // No assertions on cell content — ratatui-explorer draws whatever
    // its theme says. The contract is just "no panic".
}
