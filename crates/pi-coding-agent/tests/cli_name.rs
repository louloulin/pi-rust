//! Regression tests for `--name <text>` (upstream `pi --name` / `-n`).
//!
//! Upstream's `--name` sets the session's display name and stores it with
//! the session, so a later `--resume` shows the same name. The port parsed
//! neither the flag nor the persistence path at launch: only `/name` wrote
//! a name, and a `--print` run that never ran `/name` left `sessions.metadata`
//! without one.
//!
//! The two runs here are a control pair: the bare run proves the store is
//! readable and has no name, so the named run's assertion is the flag's doing
//! and not a reader that always answers the same thing.

use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

fn run_pi(args: &[&str]) -> Output {
    let home = TempDir::with_prefix("pi-name-home-").expect("tempdir");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pi"));
    cmd.args(args)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd.output().expect("run pi")
}

/// Every session file under `dir`, sorted. JSONL is the default backend;
/// `--storage sqlite` is not used here, so `.sqlite` would never appear.
fn session_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<std::path::PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext == "jsonl" || ext == "sqlite")
        })
        .collect();
    names.sort();
    names
}

/// The display name recorded in the session at `path`, through the store's
/// own reader — so the assertion is about the persisted entry, not about
/// the file naming.
fn session_name(path: &Path, session_id: &str) -> Option<String> {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("sqlite") => pi_session::SessionReader::open(path)
            .expect("open session")
            .session_name(session_id)
            .expect("read name"),
        _ => {
            let (header, wire, _) =
                pi_coding_agent::session_store::jsonl::read_lines(path).expect("read session");
            assert_eq!(
                header.as_ref().map(|header| header.id.as_str()),
                Some(session_id),
                "the file must hold the session the run was asked for"
            );
            pi_coding_agent::session_store::jsonl::session_name_of(
                &pi_coding_agent::session_store::jsonl::to_protocol_entries(&wire),
            )
        }
    }
}

fn base_args(dir: &Path, session_id: &str) -> Vec<String> {
    vec![
        "--print".to_string(),
        "hello".to_string(),
        "--provider".to_string(),
        "faux".to_string(),
        "--model".to_string(),
        "faux-model".to_string(),
        "--session-dir".to_string(),
        dir.display().to_string(),
        "--session".to_string(),
        session_id.to_string(),
    ]
}

#[test]
fn name_flag_persists_the_session_display_name() {
    let dir = TempDir::with_prefix("pi-name-").expect("tempdir");

    let control = base_args(dir.path(), "demo-name");
    let borrowed: Vec<&str> = control.iter().map(String::as_str).collect();
    let bare = run_pi(&borrowed);
    assert_eq!(
        bare.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&bare.stderr)
    );

    let files = session_files(dir.path());
    assert_eq!(
        files.len(),
        1,
        "the control run must write one session: {files:#?}"
    );
    assert_eq!(
        session_name(&files[0], "demo-name"),
        None,
        "a run without `--name` must not invent a display name"
    );

    let mut named = control.clone();
    named.push("--name".to_string());
    named.push("My Session".to_string());
    let borrowed: Vec<&str> = named.iter().map(String::as_str).collect();
    let run = run_pi(&borrowed);
    assert_eq!(
        run.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );

    let files = session_files(dir.path());
    assert_eq!(
        files.len(),
        1,
        "the named run must reuse the same session, not start a second: {files:#?}"
    );
    assert_eq!(
        session_name(&files[0], "demo-name").as_deref(),
        Some("My Session"),
        "`--name` must persist the display name with the session"
    );
}

#[test]
fn name_flag_is_ignored_when_sessions_are_disabled() {
    let dir = TempDir::with_prefix("pi-name-nosession-").expect("tempdir");
    let mut args = base_args(dir.path(), "demo-name");
    args.push("--no-session".to_string());
    args.push("--name".to_string());
    args.push("My Session".to_string());
    let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
    let run = run_pi(&borrowed);

    assert_eq!(
        run.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(
        session_files(dir.path()).is_empty(),
        "`--no-session` must leave nothing to name: {:#?}",
        session_files(dir.path())
    );
}
