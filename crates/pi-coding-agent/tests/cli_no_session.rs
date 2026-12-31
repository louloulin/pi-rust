//! Regression test for `--no-session` (parsed-but-unconsumed flag).
//!
//! Upstream's `createSessionManager` returns `SessionManager.inMemory(cwd)`
//! when `--no-session` is set, and it does so *before* the `--session` /
//! `--continue` / `--fork` branches — so the flag wins over all of them and the
//! run leaves nothing behind. The port parsed the flag into `Cli::no_session`
//! and never read it: `pi --print --no-session --session <id>` still opened the
//! SQLite store named by `--session` and wrote a transcript into it.
//!
//! The control run (same argv without the flag) is what makes the assertion
//! meaningful: it proves this test can see a session file at all, so a green
//! result on the flag run is the flag's doing and not a path that never writes.

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

struct RunResult {
    stdout: String,
    stderr: String,
    code: Option<i32>,
}

/// Spawn `pi <args>` under a throwaway `$HOME` so the developer's agent
/// directory (and the extensions in it) cannot influence the run.
fn run_pi(args: &[&str]) -> RunResult {
    let home = TempDir::with_prefix("pi-no-session-home-").expect("tempdir");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pi"));
    cmd.args(args)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = spawn_with_timeout(cmd, args);
    RunResult {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        code: output.status.code(),
    }
}

fn spawn_with_timeout(mut cmd: Command, args: &[&str]) -> Output {
    let mut child = cmd.spawn().expect("spawn pi");
    let started = Instant::now();
    loop {
        match child.try_wait().expect("wait for pi") {
            Some(_) => break,
            None if started.elapsed() >= COMMAND_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "`pi {}` did not exit within {COMMAND_TIMEOUT:?}",
                    args.join(" ")
                );
            }
            None => thread::sleep(Duration::from_millis(25)),
        }
    }
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    {
        use std::io::Read as _;
        child
            .stdout
            .take()
            .expect("piped stdout")
            .read_to_end(&mut stdout)
            .expect("read stdout");
        child
            .stderr
            .take()
            .expect("piped stderr")
            .read_to_end(&mut stderr)
            .expect("read stderr");
    }
    Output {
        status: child.wait().expect("collect status"),
        stdout,
        stderr,
    }
}

/// Every file the run left under `dir`, sorted, as bare names.
fn session_files(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn print_args(session_dir: &Path) -> Vec<String> {
    vec![
        "--print".to_string(),
        "hello".to_string(),
        "--provider".to_string(),
        "faux".to_string(),
        "--model".to_string(),
        "faux-model".to_string(),
        "--session-dir".to_string(),
        session_dir.display().to_string(),
        "--session".to_string(),
        "demo-id".to_string(),
    ]
}

#[test]
fn a_print_run_without_the_flag_writes_the_named_session() {
    let dir = TempDir::with_prefix("pi-no-session-control-").expect("tempdir");
    let args = print_args(dir.path());
    let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = run_pi(&borrowed);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert!(
        result.stdout.contains("(faux) hello"),
        "the faux provider answers the turn: {}",
        result.stdout
    );
    assert!(
        session_files(dir.path()).len() == 1,
        "the control run must create the named session, otherwise the flag \
         assertion below proves nothing: {:#?}",
        session_files(dir.path())
    );
}

#[test]
fn no_session_wins_over_session_and_leaves_nothing_behind() {
    let dir = TempDir::with_prefix("pi-no-session-").expect("tempdir");
    let mut args = print_args(dir.path());
    args.push("--no-session".to_string());
    let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = run_pi(&borrowed);

    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert!(
        result.stdout.contains("(faux) hello"),
        "the turn still runs in memory: {}",
        result.stdout
    );
    assert!(
        session_files(dir.path()).is_empty(),
        "`--no-session` must leave no session file behind: {:#?}",
        session_files(dir.path())
    );
}

#[test]
fn a_plain_print_run_persists_a_session_and_continue_reattaches_it() {
    // Upstream persists a session for a fresh `--print` run too — measured
    // against pi 1.1.0, which leaves
    // `~/.pi/agent/sessions/<cwd>/<iso>_<uuid>.jsonl` behind and answers a
    // later `--continue` from that file. The port fell through to "no session"
    // here, so a print turn wrote nothing, `--session-dir` was dead unless it
    // came with `--session`/`--continue`, and the next `--continue` had no
    // transcript to attach (a real run answered "I don't have a name stored for
    // you" to a name given one turn earlier).
    let dir = TempDir::with_prefix("pi-print-session-").expect("tempdir");
    let base = vec![
        "--print".to_string(),
        "hello".to_string(),
        "--provider".to_string(),
        "faux".to_string(),
        "--model".to_string(),
        "faux-model".to_string(),
        "--session-dir".to_string(),
        dir.path().display().to_string(),
    ];

    let borrowed: Vec<&str> = base.iter().map(String::as_str).collect();
    let first = run_pi(&borrowed);
    assert_eq!(first.code, Some(0), "stderr: {}", first.stderr);

    let after_first = session_files(dir.path());
    assert_eq!(
        after_first.len(),
        1,
        "a plain `--print` run must persist exactly one session: {after_first:#?}"
    );
    // Upstream's file name: an ISO stamp with `:` and `.` replaced by `-`,
    // then `_`, then the session id, then `.jsonl`. The stamp is what makes
    // "most recent session" a lexicographic sort of the names.
    assert!(
        after_first[0].ends_with(".jsonl"),
        "JSONL is the default backend: {after_first:#?}"
    );
    let (stamp, id) = after_first[0]
        .trim_end_matches(".jsonl")
        .split_once('_')
        .unwrap_or_else(|| panic!("<stamp>_<id>.jsonl expected: {after_first:#?}"));
    assert!(
        stamp.starts_with("20") && stamp.ends_with('Z') && !stamp.contains(':'),
        "unexpected timestamp prefix: {stamp}"
    );
    assert_eq!(
        id.len(),
        36,
        "the session id is an upstream-shaped uuid: {id}"
    );

    let mut continued = base.clone();
    continued.push("--continue".to_string());
    let borrowed: Vec<&str> = continued.iter().map(String::as_str).collect();
    let second = run_pi(&borrowed);
    assert_eq!(second.code, Some(0), "stderr: {}", second.stderr);

    assert_eq!(
        session_files(dir.path()),
        after_first,
        "`--continue` must attach the session the print run just wrote, not mint another"
    );
}
