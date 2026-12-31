//! End-to-end coverage for [`ThemeController`] hot-reload wiring.
//!
//! The mtime-polling core lives in
//! [`pi_tui::utils::theme_watcher`]; the buffer-rendering side is
//! covered by `tests/app_theme.rs::hot_reload_picks_up_an_edited_custom_theme_file`.
//! This file slots between them: it drives the controller directly so
//! a regression in `enable_hot_reload`, `poll_theme_change`, or the
//! `source_path` short-circuit cannot pass the controller without
//! firing here.
//!
//! Tests build their own dark-theme fixtures inside a temp dir so
//! they do not depend on the workspace's `assets/themes/dark.json`
//! and can run in any order.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use pi_tui::theme::{load_theme_from_path, ColorMode, ColorValue, ThemeController, ThemeError};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn tempdir() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!(
        "pi-tui-theme-controller-test-{}-{}",
        std::process::id(),
        n,
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

fn write(path: &Path, body: &str) {
    let mut f = std::fs::File::create(path).expect("create");
    f.write_all(body.as_bytes()).expect("write");
    f.sync_all().ok();
}

/// Copy the workspace's real `dark.json` fixture into `dir`. Most
/// tests want a *valid* theme on disk so `load_theme_from_path`
/// succeeds — writing `{}` would fail validation (missing
/// `name`/required colour slots) and surface as `InvalidJson`, which
/// is exactly what `poll_returns_err_when_the_file_becomes_invalid_json`
/// wants, and exactly what every other test does not.
fn install_dark_fixture(dir: &Path) -> PathBuf {
    let src = fixture_path();
    let dst = dir.join("dark.json");
    std::fs::copy(&src, &dst).expect("copy dark.json fixture");
    dst
}

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join("themes")
        .join("dark.json")
}

#[test]
fn enable_hot_reload_is_a_no_op_for_built_in_themes() {
    let mut controller = ThemeController::init(Some("dark"), ColorMode::TrueColor, None);
    // Built-ins have no source path, so the watcher must not arm
    // even when asked.
    controller.enable_hot_reload();
    assert!(!controller.hot_reload_enabled());
    assert!(controller.watched_path().is_none());
}

#[test]
fn enable_hot_reload_arms_a_watcher_for_custom_themes() {
    let dir = tempdir();
    let path = install_dark_fixture(&dir);
    let theme = load_theme_from_path(&path, ColorMode::TrueColor).expect("loads");
    let mut controller =
        ThemeController::init(Some("dark"), ColorMode::TrueColor, Some(dir.clone()));
    // Re-install the file-loaded theme so source_path sticks.
    controller.set_theme_instance(theme);
    controller.enable_hot_reload();
    assert!(
        controller.hot_reload_enabled(),
        "watcher arms on a file-loaded theme"
    );
    assert_eq!(
        controller.watched_path(),
        Some(path.as_path()),
        "watcher path matches the theme source"
    );
}

#[test]
fn poll_returns_none_when_nothing_has_changed() {
    let dir = tempdir();
    let path = install_dark_fixture(&dir);
    let theme = load_theme_from_path(&path, ColorMode::TrueColor).expect("loads");
    let mut controller = ThemeController::init(Some("dark"), ColorMode::TrueColor, Some(dir));
    controller.set_theme_instance(theme);
    controller.enable_hot_reload();
    // First poll sees the file (last_mtime was None) and returns
    // Some — the controller intentionally surfaces the initial state
    // so callers can preload the active theme into the watcher cache.
    assert!(controller.poll_theme_change().is_some());
    assert!(
        controller.poll_theme_change().is_none(),
        "subsequent polls stay idle"
    );
}

#[test]
fn poll_returns_some_after_an_edit() {
    let dir = tempdir();
    let path = install_dark_fixture(&dir);
    let theme = load_theme_from_path(&path, ColorMode::TrueColor).expect("loads");
    let mut controller = ThemeController::init(Some("dark"), ColorMode::TrueColor, Some(dir));
    controller.set_theme_instance(theme);
    controller.enable_hot_reload();
    let _ = controller.poll_theme_change();

    // Mutate the file. Sleep first so the new mtime lands strictly
    // after the previous one even on second-resolution filesystems.
    std::thread::sleep(Duration::from_millis(50));
    let mut bytes = std::fs::read(&path).expect("read");
    let needle = b"\"text\": \"text\"";
    let pos = bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("text slot");
    bytes.splice(
        pos..pos + needle.len(),
        Vec::from(&b"\"text\": \"#ff0000\""[..]),
    );
    write(&path, std::str::from_utf8(&bytes).unwrap());

    let outcome = controller.poll_theme_change();
    match outcome {
        Some(Ok(theme)) => {
            // The new theme reflects the edit — `text` is now red.
            match theme.fg_value(pi_tui::theme::ThemeColor::Text) {
                Some(ColorValue::Hex(hex)) => assert_eq!(hex, "#ff0000"),
                other => panic!("text slot did not flip: {other:?}"),
            }
        }
        Some(Err(err)) => panic!("reload returned an error: {err}"),
        None => panic!("edit must surface as Some"),
    }
}

#[test]
fn poll_returns_err_when_the_file_becomes_invalid_json() {
    let dir = tempdir();
    let path = install_dark_fixture(&dir);
    let theme = load_theme_from_path(&path, ColorMode::TrueColor).expect("loads");
    let mut controller = ThemeController::init(Some("dark"), ColorMode::TrueColor, Some(dir));
    controller.set_theme_instance(theme);
    controller.enable_hot_reload();
    let _ = controller.poll_theme_change();

    std::thread::sleep(Duration::from_millis(50));
    write(&path, "{ this is not json");
    match controller.poll_theme_change() {
        Some(Err(ThemeError::InvalidJson { .. })) => {}
        Some(Err(other)) => panic!("expected InvalidJson, got {other:?}"),
        Some(Ok(_)) => panic!("malformed JSON must surface as Err"),
        None => panic!("edit must surface as Some"),
    }
}

#[test]
fn disable_hot_reload_drops_the_watcher() {
    let dir = tempdir();
    let path = install_dark_fixture(&dir);
    let theme = load_theme_from_path(&path, ColorMode::TrueColor).expect("loads");
    let mut controller = ThemeController::init(Some("dark"), ColorMode::TrueColor, Some(dir));
    controller.set_theme_instance(theme);
    controller.enable_hot_reload();
    assert!(controller.hot_reload_enabled());
    controller.disable_hot_reload();
    assert!(!controller.hot_reload_enabled());
    assert!(controller.poll_theme_change().is_none());
}

#[test]
fn re_enabling_keeps_the_mtime_cache_when_the_path_is_unchanged() {
    let dir = tempdir();
    let path = install_dark_fixture(&dir);
    let theme = load_theme_from_path(&path, ColorMode::TrueColor).expect("loads");
    let mut controller = ThemeController::init(Some("dark"), ColorMode::TrueColor, Some(dir));
    controller.set_theme_instance(theme);
    controller.enable_hot_reload();
    // Drain the initial poll, then re-arm on the same path. The
    // re-arm must NOT reset the cache; otherwise the next poll
    // would re-fire on a file we just wrote ourselves.
    assert!(controller.poll_theme_change().is_some());
    controller.enable_hot_reload();
    assert!(controller.poll_theme_change().is_none());
}
