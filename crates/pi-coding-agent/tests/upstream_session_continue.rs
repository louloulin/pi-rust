//! Parity case: a session transcript written by the *TypeScript*
//! implementation is continued by this port.
//!
//! Everything else in the session-store tests round-trips a file this port
//! wrote, which only proves the writer and the reader agree with each other.
//! This test hands the port a file produced by
//! `scripts/parity/make_upstream_session.mjs`, which mirrors
//! `SessionManager.newSession` / `appendEntry` in
//! `packages/coding-agent/src/core/session-manager.ts` line for line, and
//! checks three things:
//!
//!   1. `--continue` picks that file up at all (it keys on the
//!      `{"type":"session"}` header, so a file in the wrong shape is invisible);
//!   2. the new turn is appended to the *same* file rather than a new one;
//!   3. the appended entry continues upstream's id chain instead of restarting
//!      at `1` — a restarted chain would fork the tree and make upstream's
//!      `getTree()` show two roots.
//!
//! The script also writes the user turn as a bare string, which is the union
//! arm (`string | Content[]`) upstream's own writer uses.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

fn parity_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("repo root")
        .join("scripts/parity/make_upstream_session.mjs")
}

struct RunResult {
    stdout: String,
    stderr: String,
    code: Option<i32>,
}

/// Spawn `pi <args>` under a throwaway `$HOME` so the developer's agent
/// directory (and the extensions in it) cannot influence the run.
fn run_pi(args: &[&str]) -> RunResult {
    let home = TempDir::with_prefix("pi-upstream-continue-home-").expect("tempdir");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pi"));
    cmd.args(args)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .current_dir(std::env::temp_dir())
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

fn session_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Have `node` write the upstream-shaped transcript and return its path.
fn write_upstream_session(root: &Path) -> PathBuf {
    let output = Command::new("node").arg(parity_script()).arg(root).output();
    let output = match output {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            panic!("`node` is required for the parity case; install Node 22+ and re-run")
        }
        Err(error) => panic!("failed to run node: {error}"),
    };
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "make_upstream_session.mjs failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    PathBuf::from(stdout.trim())
}

#[test]
fn continue_attaches_a_session_written_by_the_typescript_implementation() {
    let root = TempDir::with_prefix("pi-upstream-session-").expect("tempdir");
    let written = write_upstream_session(root.path());
    let before = std::fs::read_to_string(&written).expect("read written session");
    let before_lines: Vec<&str> = before.lines().collect();
    assert_eq!(before_lines.len(), 4, "header + 3 entries written by node");

    // The script nests the file under `safePath` the way upstream's default
    // directory does. An explicit `--session-dir` is used as given, so point
    // it at the directory node actually wrote into.
    let session_dir = written.parent().expect("session file has a parent");
    let session_dir_display = session_dir.display().to_string();
    assert!(
        session_dir
            .file_name()
            .expect("session dir name")
            .to_string_lossy()
            .starts_with("--"),
        "the script must use upstream's safePath nesting: {session_dir_display}"
    );

    let args = vec![
        "--print",
        "and the tokenizer?",
        "--provider",
        "faux",
        "--model",
        "faux-model",
        "--session-dir",
        session_dir_display.as_str(),
        "--continue",
    ];
    let result = run_pi(&args);
    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    // The faux provider replies with its default script regardless of the
    // prompt, so the assertion is that the turn ran at all — the transcript
    // checks below are what prove it ran *in the continued session*.
    assert!(
        result.stdout.contains("(faux) hello"),
        "the faux provider answers the new turn: {}",
        result.stdout
    );

    assert_eq!(
        session_files(session_dir).len(),
        1,
        "`--continue` must attach the upstream file, not mint a second session"
    );

    let after = std::fs::read_to_string(&written).expect("read continued session");
    let after_lines: Vec<&str> = after.lines().collect();
    assert!(
        after_lines.len() > before_lines.len(),
        "the turn must be appended: {} lines -> {}",
        before_lines.len(),
        after_lines.len()
    );

    // Everything node wrote survives verbatim: a continuation must not
    // rewrite history, because upstream appends and nothing else.
    for (index, line) in before_lines.iter().enumerate() {
        assert_eq!(
            after_lines[index], *line,
            "line {index} changed during continuation"
        );
    }

    // The appended entries continue the id chain from `3`, the last id node
    // wrote. A chain that restarts at `1` would render as a second root.
    let appended: Vec<serde_json::Value> = after_lines[before_lines.len()..]
        .iter()
        .map(|line| serde_json::from_str(line).expect("appended line is JSON"))
        .collect();
    let mut expected_parent = Some("3".to_string());
    for entry in &appended {
        assert_eq!(
            entry["parentId"],
            serde_json::json!(expected_parent),
            "appended entry does not continue node's chain: {entry}"
        );
        expected_parent = entry["id"].as_str().map(str::to_string);
    }

    // The bare-string user turn node wrote is readable: it is still on disk,
    // and the port did not silently drop the file for failing to parse it.
    let user_turn: serde_json::Value =
        serde_json::from_str(before_lines[1]).expect("node's user turn parses");
    assert_eq!(
        user_turn["message"]["content"],
        "what did we decide about the parser?"
    );
}
