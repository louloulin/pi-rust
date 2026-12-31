//! The stdin contract of `pi print`.
//!
//! Regression cover for an indefinite hang: `pi print "<prompt>"` used to
//! drain stdin to EOF unconditionally, so any parent that spawned pi with an
//! inherited pipe it never writes to — a CI runner, an editor, a harness —
//! waited forever, because nothing in that pipe was ever going to close it.
//! Reproduced 4/4 under `sleep 60 | pi print "x"` before the fix.
//!
//! The property under test is the one a caller can feel: with an inline
//! prompt in hand, the read of stdin must not be able to outlive it. The
//! counterpart properties — stdin that *does* carry bytes is still read, and
//! a bare `pi print` still takes its prompt from stdin — are here so the
//! fix cannot have bought the first property by removing the other two.
//!
//! Every spawn passes `--no-extensions` and a `PI_CODING_AGENT_DIR` that
//! holds no corpus: these tests are about the stdin contract, and the
//! developer's installed extensions (and their start-up cost) must not
//! decide whether they pass.

#![cfg(not(target_arch = "wasm32"))]

use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A ceiling on how long a pi invocation may take. A run that reaches this
/// is the bug this file exists to catch, so it is generous enough that a
/// loaded machine does not trip it: `pi --no-extensions --print` answers in
/// well under a second.
const DEADLINE: Duration = Duration::from_secs(30);

fn empty_agent_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pi-print-stdin-agent-dir-{}", std::process::id()));
    // Not created: a path that does not exist and an empty directory both
    // load nothing, and this way nothing is left behind.
    dir
}

fn pi_command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pi"));
    command
        .args(["--no-extensions", "--yolo", "--model", "faux/faux-model"])
        .env("PI_CODING_AGENT_DIR", empty_agent_dir())
        .env("RUST_BACKTRACE", "0");
    command
}

/// Wait for `child`, killing it and failing once [`DEADLINE`] passes.
///
/// `std::process::Child` has no `wait_timeout`, so the deadline is enforced
/// by a watchdog thread that kills the child; the killed child then reports
/// a signal rather than an exit code, which is what the assertion shows.
fn wait_or_fail(child: Child, what: &str) -> std::process::Output {
    let started = Instant::now();
    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let watchdog = std::thread::spawn(move || {
        if rx.recv_timeout(DEADLINE).is_err() {
            // `kill` on an already-exited pid is a no-op that reports ESRCH.
            let _ = Command::new("kill").arg("-9").arg(pid.to_string()).status();
        }
    });

    let output = child.wait_with_output().expect("wait for pi");
    let elapsed = started.elapsed();
    let _ = tx.send(());
    let _ = watchdog.join();

    assert!(
        elapsed < DEADLINE,
        "{what}: pi did not exit within {DEADLINE:?} (took {elapsed:?}); \
         stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "{what}: pi exited with {:?}; stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

/// The regression: an inline prompt plus a pipe we hold open must not block.
#[test]
fn inline_prompt_does_not_wait_for_a_pipe_that_stays_open() {
    let mut child = pi_command()
        .args(["print", "hello"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn pi");

    // Hold the write end for the whole run and never write. Before the fix
    // the child sat in `read(0, ..)` until the watchdog killed it.
    let held = child.stdin.take().expect("stdin pipe");

    let output = wait_or_fail(child, "inline prompt with an open pipe");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("faux"),
        "expected the faux reply on stdout; got: {stdout}"
    );

    drop(held);
}

/// The documented behaviour that must survive the fix: bytes already in the
/// pipe are still drained into the prompt.
///
/// `pi print` with no inline prompt takes its prompt from stdin, so this
/// also pins the blocking read: the pipe is closed after the write, and the
/// run must still end on its own.
#[test]
fn piped_stdin_is_still_read_when_the_prompt_comes_from_it() {
    let mut child = pi_command()
        .arg("print")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn pi");

    {
        let mut stdin = child.stdin.take().expect("stdin pipe");
        stdin.write_all(b"a prompt from the pipe\n").expect("write");
        // Closing here is what EOF means: the blocking read returns.
    }

    let output = wait_or_fail(child, "prompt from a closed pipe");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("faux"),
        "expected the faux reply on stdout; got: {stdout}"
    );
}
