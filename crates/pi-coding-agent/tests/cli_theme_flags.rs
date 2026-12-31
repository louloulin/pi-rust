//! `--use-theme`, `--no-themes` and `--tui-mode` are no longer inert.
//!
//! All three used to be parsed by `cli.rs` and then dropped: `pi
//! --use-theme light` rendered with the default palette and `pi --tui-mode
//! regular` silently ran full-screen anyway. These tests pin the behaviour
//! the port now implements (`regular` selects the main-screen renderer).

#![cfg(not(target_arch = "wasm32"))]

use std::process::{Command, Output};

use pi_coding_agent::theme_selection::{resolve_theme, resolve_tui_mode, TuiMode};
use tempfile::TempDir;

/// Run the binary with `--print <prompt>` so nothing takes the terminal.
/// The mode and theme flags are validated before any mode runs, so the
/// prompt is never executed. `--print` takes its prompt as an inline
/// value, so the flags have to come first.
///
/// `HOME` is a throwaway directory and the provider is `faux`: an accepted
/// flag lets the run continue to a full startup, and startup reads
/// `~/.pi/agent`. Sharing the developer's there would load their
/// extensions, pick up their credentials and reach the network, so the
/// assertion on an accepted theme would depend on the machine instead of
/// on the flag.
fn run(args: &[&str]) -> (TempDir, Output) {
    let home = TempDir::with_prefix("pi-theme-flags-home-").expect("tempdir");
    let output = Command::new(env!("CARGO_BIN_EXE_pi"))
        .args(args)
        .args([
            "--provider",
            "faux",
            "--model",
            "faux-model",
            "--session-dir",
            home.path().to_str().expect("utf-8 home"),
            "--print",
            "hi",
        ])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env_remove("PI_CODING_AGENT_DIR")
        .output()
        .expect("spawn pi");
    (home, output)
}

#[test]
fn tui_mode_fullscreen_is_accepted() {
    assert_eq!(
        resolve_tui_mode(Some("fullscreen")).unwrap(),
        TuiMode::Fullscreen
    );
}

#[test]
fn tui_mode_regular_is_accepted() {
    assert_eq!(resolve_tui_mode(Some("regular")).unwrap(), TuiMode::Regular);
    let (_home, output) = run(&["--tui-mode", "regular"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr was: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn an_unknown_tui_mode_is_rejected_like_upstream() {
    let (_home, output) = run(&["--tui-mode", "fancy"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Invalid TUI mode \"fancy\". Valid values: regular, fullscreen"),
        "stderr was: {stderr}"
    );
}

#[test]
fn a_builtin_theme_name_is_accepted() {
    let (_home, output) = run(&["--use-theme", "light"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "--use-theme light must be accepted and the run must complete; stderr was: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("Unknown theme"),
        "--use-theme light must not be rejected; stderr was: {stderr}"
    );
}

#[test]
fn an_unknown_theme_name_fails_with_a_reason_and_exit_one() {
    let (_home, output) = run(&["--use-theme", "definitely-not-a-theme"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Unknown theme \"definitely-not-a-theme\""),
        "stderr was: {stderr}"
    );
}

#[test]
fn no_themes_still_allows_a_builtin_theme() {
    // `--no-themes` turns off *discovery*, not the built-ins: upstream's
    // own help says "Disable theme discovery and loading", and a run with
    // no custom themes must still be able to ask for `dark`.
    let selection = resolve_theme(Some("dark"), true).unwrap().unwrap();
    assert_eq!(selection.name, "dark");
    assert_eq!(selection.custom_dir, None);
}
