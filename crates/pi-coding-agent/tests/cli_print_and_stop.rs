//! Regression tests for the print-and-stop CLI flags (`--version`,
//! `--list-models`).
//!
//! Both flags were parsed by the port's clap struct and then never read:
//! `pi --list-models` fell through into interactive mode (no table, no
//! exit) and `pi --version` did not exist at all, so the two commands a
//! script reaches for first were the two that did not work. These tests
//! spawn the real binary with a bounded wall clock, because the failure
//! mode of the regression is "starts a session and hangs", not "prints the
//! wrong text".
//!
//! They also pin the `-v` binding: upstream answers `-v` with the version,
//! so a port that kept `-v` on `--verbose` would answer a different
//! question with the same keystroke.

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// Wall-clock ceiling for a print-and-stop flag. Reaching it means the flag
/// fell through into a mode that waits for input.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

struct RunResult {
    stdout: String,
    stderr: String,
    code: Option<i32>,
}

/// Spawn `pi <args>` under a throwaway `$HOME` so the developer's agent
/// directory (and the extensions in it) cannot influence the output.
fn run_pi(args: &[&str]) -> RunResult {
    run_pi_env(args, &[])
}

fn run_pi_env(args: &[&str], envs: &[(&str, &str)]) -> RunResult {
    let home = TempDir::with_prefix(format!("pi-print-and-stop-{}-", std::process::id()))
        .expect("tempdir");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pi"));
    cmd.args(args)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env_remove("PI_CODING_AGENT_DIR")
        .env_remove("PI_PROVIDER")
        .env_remove("PI_MODEL")
        .env_remove("DEEPSEEK_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let output = spawn_with_timeout(cmd, args);
    RunResult {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        code: output.status.code(),
    }
}

/// Spawn `pi`, drain both pipes, and kill it if it outlives the ceiling.
///
/// The pipes are drained *while* the child runs, not after it exits: the
/// catalogue is larger than the 64 KiB pipe buffer, so a wait-then-read
/// harness deadlocks on `--list-models` and reports a hang that is the
/// harness's own. Reaching the ceiling means the flag really did fall
/// through into a mode that waits for input.
fn spawn_with_timeout(mut cmd: Command, args: &[&str]) -> Output {
    use std::io::Read as _;

    let mut child = cmd.spawn().expect("spawn pi");
    let mut stdout_pipe = child.stdout.take().expect("piped stdout");
    let mut stderr_pipe = child.stderr.take().expect("piped stderr");

    let stdout_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        stdout_pipe.read_to_end(&mut buf).expect("read stdout");
        buf
    });
    let stderr_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        stderr_pipe.read_to_end(&mut buf).expect("read stderr");
        buf
    });

    let started = Instant::now();
    let status = loop {
        match child.try_wait().expect("wait for pi") {
            Some(status) => break status,
            None if started.elapsed() >= COMMAND_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                panic!(
                    "`pi {}` did not exit within {COMMAND_TIMEOUT:?}",
                    args.join(" ")
                );
            }
            None => thread::sleep(Duration::from_millis(25)),
        }
    };

    let stdout = stdout_reader.join().expect("stdout reader");
    let stderr = stderr_reader.join().expect("stderr reader");
    Output {
        status,
        stdout,
        stderr,
    }
}

/// The catalogue rows of a `list-models` run, one `provider/id` per line.
fn catalog_rows(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| {
            let mut cols = line.split_whitespace();
            let provider = cols.next()?;
            let model = cols.next()?;
            if provider == "provider" || provider == "No" {
                return None;
            }
            Some(format!("{provider}/{model}"))
        })
        .collect()
}

#[test]
fn dash_dash_version_prints_a_version_and_exits() {
    let result = run_pi(&["--version"]);
    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    let version = result.stdout.trim();
    assert!(
        version.chars().next().is_some_and(|c| c.is_ascii_digit()),
        "expected a bare version on stdout, got {version:?}"
    );
    assert!(!version.contains(' '), "expected no words: {version:?}");
}

#[test]
fn short_v_is_the_version_not_verbose() {
    let long = run_pi(&["--version"]);
    let short = run_pi(&["-v"]);
    assert_eq!(short.code, Some(0), "stderr: {}", short.stderr);
    assert_eq!(
        short.stdout, long.stdout,
        "`-v` must answer the same question as `--version`"
    );
}

#[test]
fn list_models_flag_prints_the_table_and_exits() {
    // Upstream lists only *available* models. Without credentials that is the
    // actionable empty-state message; with a provider credential the matching
    // catalogue rows are printed.
    let empty = run_pi(&["--list-models"]);
    assert_eq!(empty.code, Some(0), "stderr: {}", empty.stderr);
    assert!(
        empty.stdout.starts_with("No models available."),
        "expected upstream's no-models guidance, got {:?}",
        empty.stdout
    );

    let result = run_pi_env(&["--list-models"], &[("DEEPSEEK_API_KEY", "test-key")]);
    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    let rows = catalog_rows(&result.stdout);
    assert!(
        rows.iter().any(|r| r == "deepseek/deepseek-v4-pro"),
        "expected available DeepSeek rows, got {rows:?}"
    );
    assert!(
        rows.iter().all(|r| r.starts_with("deepseek/")),
        "only credentialed providers belong in the table: {rows:?}"
    );
}

#[test]
fn list_models_search_narrows_the_table() {
    let envs = [("DEEPSEEK_API_KEY", "test-key")];
    let full = catalog_rows(&run_pi_env(&["--list-models"], &envs).stdout);
    let filtered = catalog_rows(&run_pi_env(&["--list-models", "r1"], &envs).stdout);
    assert!(!filtered.is_empty(), "`--list-models r1` matched nothing");
    assert!(
        filtered.len() < full.len(),
        "a search must narrow the table ({} of {})",
        filtered.len(),
        full.len()
    );
    for row in &filtered {
        assert!(
            full.contains(row),
            "search invented a row that is not in the catalogue: {row}"
        );
    }
    assert!(
        filtered.contains(&"deepseek/deepseek-r1".to_string()),
        "expected deepseek/deepseek-r1 among the matches, got {filtered:?}"
    );
}

#[test]
fn list_models_search_with_no_matches_is_an_empty_table_not_an_error() {
    let result = run_pi_env(
        &["--list-models", "zzq-not-a-model"],
        &[("DEEPSEEK_API_KEY", "test-key")],
    );
    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert_eq!(
        result.stdout.trim(),
        "No models matching \"zzq-not-a-model\"",
        "upstream reports an empty fuzzy match with a sentence, not an error"
    );
    assert!(catalog_rows(&result.stdout).is_empty());
}

#[test]
fn list_models_subcommand_and_flag_agree() {
    let envs = [("DEEPSEEK_API_KEY", "test-key")];
    let flag = run_pi_env(&["--list-models", "r1"], &envs);
    let subcommand = run_pi_env(&["list-models", "r1"], &envs);
    assert_eq!(subcommand.code, Some(0), "stderr: {}", subcommand.stderr);
    assert_eq!(flag.stdout, subcommand.stdout);
    assert!(!catalog_rows(&flag.stdout).is_empty());
}

#[test]
fn version_subcommand_still_prints_a_version() {
    let result = run_pi(&["version"]);
    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    assert!(
        result.stdout.contains(env!("CARGO_PKG_VERSION")),
        "`pi version` must name the port's version, got {:?}",
        result.stdout
    );
}

#[test]
fn list_models_does_not_create_a_session_directory() {
    let home = TempDir::with_prefix("pi-print-and-stop-sessions-").expect("tempdir");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pi"));
    cmd.arg("--list-models")
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let _ = spawn_with_timeout(cmd, &["--list-models"]);
    let sessions = home.path().join(".pi").join("sessions");
    assert!(
        !sessions.exists(),
        "a print-and-stop flag must not start a session; found {}",
        sessions.display()
    );
}

#[test]
fn invalid_mode_is_rejected_with_upstream_wording() {
    let result = run_pi(&["--mode", "bogus", "--print", "hi"]);
    assert_eq!(result.code, Some(1), "stderr: {}", result.stderr);
    assert!(
        result
            .stderr
            .contains("Invalid mode \"bogus\". Valid values: text, json, rpc"),
        "expected upstream's wording on stderr, got {:?}",
        result.stderr
    );
    assert!(result.stdout.is_empty(), "nothing may reach stdout");
}

#[test]
fn mode_json_selects_the_ndjson_surface() {
    let result = run_pi(&[
        "--mode",
        "json",
        "--provider",
        "faux",
        "--model",
        "faux-model",
        "--print",
        "say hi",
    ]);
    assert_eq!(result.code, Some(0), "stderr: {}", result.stderr);
    let lines: Vec<&str> = result
        .stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    assert!(
        lines.len() > 1,
        "`--mode json` streams one JSON object per line, got {:?}",
        result.stdout
    );
    for line in &lines {
        let event: serde_json::Value =
            serde_json::from_str(line).unwrap_or_else(|err| panic!("not JSON ({err}): {line}"));
        assert!(
            event.get("type").is_some(),
            "every event carries a `type` tag: {line}"
        );
    }
}

/// `--mode text` is the default surface, so it must not change the output.
#[test]
fn mode_text_matches_the_default() {
    let with_flag = run_pi(&[
        "--mode",
        "text",
        "--provider",
        "faux",
        "--model",
        "faux-model",
        "--print",
        "say hi",
    ]);
    let without = run_pi(&[
        "--provider",
        "faux",
        "--model",
        "faux-model",
        "--print",
        "say hi",
    ]);
    assert_eq!(with_flag.code, Some(0), "stderr: {}", with_flag.stderr);
    assert_eq!(with_flag.stdout, without.stdout);
}

/// Guard against the whole file silently passing because the binary is not
/// the one under test.
#[test]
fn the_binary_under_test_is_the_workspace_build() {
    assert!(Path::new(env!("CARGO_BIN_EXE_pi")).is_file());
}
