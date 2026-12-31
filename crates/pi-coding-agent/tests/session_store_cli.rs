//! End-to-end coverage for `pi session` against the JSONL default.
//!
//! The default backend is upstream's append-only JSONL, so every one of
//! these commands has to work against a `.jsonl` transcript — not just a
//! `.sqlite` database. The fixture below is written in upstream's on-disk
//! shape (header line, then v3 entries) so the assertions are about what
//! the TypeScript build would leave behind, not about this port's own
//! writer.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn pi() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pi"))
}

/// An agent dir with nothing in it, so a run cannot pick up the developer's
/// own `~/.pi/agent` sessions (`PI_CODING_AGENT_DIR` outranks `HOME`).
fn empty_agent_dir() -> PathBuf {
    std::env::temp_dir().join(format!("pi-session-cli-empty-{}", std::process::id()))
}

fn run_in(agent_dir: &Path, args: &[&str]) -> (bool, Option<i32>, String, String) {
    let output = Command::new(pi())
        .args(args)
        .env("PI_CODING_AGENT_DIR", agent_dir)
        .output()
        .expect("run pi");
    (
        output.status.success(),
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn run(args: &[&str]) -> (bool, Option<i32>, String, String) {
    run_in(&empty_agent_dir(), args)
}

/// One JSON object per stdout line.
fn json_lines(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap_or_else(|err| panic!("{line:?}: {err}")))
        .collect()
}

/// A three-entry upstream transcript: a user turn, an assistant turn that
/// reports usage, and the `session_info` entry `--name` / `/name` writes.
const TRANSCRIPT: &[&str] = &[
    r#"{"type":"session","version":3,"id":"s-jsonl","timestamp":"2026-10-13T07:55:12.345Z","cwd":"/tmp/demo"}"#,
    r#"{"type":"message","id":"1","parentId":null,"timestamp":"2026-10-13T07:55:13.000Z","message":{"role":"user","content":"hi"}}"#,
    r#"{"type":"message","id":"2","parentId":"1","timestamp":"2026-10-13T07:55:14.000Z","message":{"role":"assistant","content":[{"type":"text","text":"ok"}],"model":"m","stopReason":"stop","usage":{"input":10,"output":5,"cacheRead":2,"cacheWrite":0,"totalTokens":17}}}"#,
    r#"{"type":"session_info","id":"3","parentId":"2","timestamp":"2026-10-13T07:55:15.000Z","name":"my session"}"#,
];

/// Write the fixture as an upstream session file and return its path.
fn transcript(dir: &Path) -> PathBuf {
    let path = dir.join("2026-10-13T07-55-12-345Z_s-jsonl.jsonl");
    let body: String = TRANSCRIPT
        .iter()
        .map(|line| format!("{line}\n"))
        .collect::<Vec<_>>()
        .concat();
    std::fs::write(&path, body).expect("write transcript");
    path
}

#[test]
fn list_reports_a_jsonl_session_with_its_backend_name_and_count() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = transcript(dir.path());
    let (ok, code, stdout, stderr) =
        run(&["session", "list", "--database", path.to_str().unwrap()]);
    assert!(ok, "session list failed ({code:?})\nstderr:\n{stderr}");

    let lines = json_lines(&stdout);
    assert_eq!(lines.len(), 1, "{stdout}");
    assert_eq!(lines[0]["id"], "s-jsonl");
    assert_eq!(lines[0]["storage"], "jsonl");
    assert_eq!(lines[0]["name"], "my session");
    assert_eq!(lines[0]["entries"], 3, "{lines:?}");
    assert_eq!(lines[0]["cwd"], "/tmp/demo");
}

#[test]
fn list_with_no_database_walks_the_upstream_session_tree() {
    // Upstream scopes sessions per working directory, so discovery has to
    // look one level below `sessions/` — a flat scan of the root would
    // report nothing at all on a real install.
    let dir = tempfile::tempdir().expect("tempdir");
    let sessions = dir.path().join("sessions").join("--tmp-demo--");
    std::fs::create_dir_all(&sessions).expect("create session dir");
    let path = transcript(&sessions);

    let (ok, _, stdout, stderr) = run_in(dir.path(), &["session", "list"]);
    assert!(ok, "session list failed\nstderr:\n{stderr}");

    let lines = json_lines(&stdout);
    assert_eq!(lines.len(), 1, "{stdout}");
    assert_eq!(lines[0]["id"], "s-jsonl");
    assert_eq!(lines[0]["database"], path.display().to_string());
}

#[test]
fn show_prints_every_stored_entry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = transcript(dir.path());
    let (ok, _, stdout, stderr) = run(&[
        "session",
        "show",
        "s-jsonl",
        "--database",
        path.to_str().unwrap(),
    ]);
    assert!(ok, "session show failed\nstderr:\n{stderr}");

    let lines = json_lines(&stdout);
    assert_eq!(lines.len(), 3, "{stdout}");
    assert_eq!(lines[0]["type"], "user_message");
    assert_eq!(lines[1]["type"], "assistant_message");
    assert_eq!(lines[2]["kind"], "session_name", "{lines:?}");
    assert_eq!(lines[2]["payload"]["name"], "my session");
}

#[test]
fn stats_recomputes_from_the_transcript_and_uses_upstream_usage_names() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = transcript(dir.path());
    let (ok, _, stdout, stderr) = run(&[
        "session",
        "stats",
        "s-jsonl",
        "--database",
        path.to_str().unwrap(),
    ]);
    assert!(ok, "session stats failed\nstderr:\n{stderr}");

    let report: Value = serde_json::from_str(stdout.trim()).expect("one JSON object");
    assert_eq!(report["session_id"], "s-jsonl");
    assert_eq!(report["storage"], "jsonl");
    // Only the two `message` entries count — the `session_info` entry is not
    // a message, matching upstream's `incrementMessageCount`.
    assert_eq!(report["message_count"], 2, "{report}");
    assert_eq!(report["consistent"], true);
    let usage = &report["usage"];
    assert_eq!(usage["input"], 10, "{usage}");
    assert_eq!(usage["output"], 5, "{usage}");
    assert_eq!(usage["cacheRead"], 2, "{usage}");
    assert_eq!(usage["totalTokens"], 17, "{usage}");
    assert!(
        usage.get("cache_read").is_none() && usage.get("total").is_none(),
        "usage must use upstream's camelCase names: {usage}"
    );
}

#[test]
fn export_streams_the_transcript_byte_for_byte() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = transcript(dir.path());
    let (ok, _, stdout, stderr) = run(&[
        "session",
        "export",
        "s-jsonl",
        "--database",
        path.to_str().unwrap(),
    ]);
    assert!(ok, "session export failed\nstderr:\n{stderr}");
    assert_eq!(
        stdout,
        std::fs::read_to_string(&path).expect("read source"),
        "a JSONL export must round-trip exactly"
    );
}

#[test]
fn export_to_a_file_writes_the_transcript_and_reports_the_count() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = transcript(dir.path());
    let destination = dir.path().join("nested").join("out.jsonl");
    let (ok, _, stdout, stderr) = run(&[
        "session",
        "export",
        "s-jsonl",
        "--database",
        path.to_str().unwrap(),
        "--output",
        destination.to_str().unwrap(),
    ]);
    assert!(ok, "session export failed\nstderr:\n{stderr}");

    let report: Value = serde_json::from_str(stdout.trim()).expect("one JSON object");
    assert_eq!(report["entries_written"], 3, "{report}");
    assert_eq!(
        std::fs::read_to_string(&destination).expect("read export"),
        std::fs::read_to_string(&path).expect("read source"),
        "the exported file must be the transcript"
    );
}

#[test]
fn a_mismatched_session_id_is_an_error_not_an_empty_success() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = transcript(dir.path());
    for subcommand in ["show", "stats", "export"] {
        let (ok, code, stdout, stderr) = run(&[
            "session",
            subcommand,
            "not-this-one",
            "--database",
            path.to_str().unwrap(),
        ]);
        assert!(
            !ok,
            "{subcommand} must fail for an unknown id, got:\n{stdout}"
        );
        assert_eq!(
            code,
            Some(1),
            "{subcommand}: stdout:\n{stdout}\nstderr:\n{stderr}"
        );
        assert!(
            stderr.contains("not-this-one"),
            "{subcommand} must name the session it could not find:\n{stderr}"
        );
    }
}

#[test]
fn a_file_that_is_not_a_session_is_rejected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("notes.txt");
    std::fs::write(&path, "hello").expect("write");
    for args in [
        vec!["session", "list", "--database", path.to_str().unwrap()],
        vec![
            "session",
            "show",
            "s-jsonl",
            "--database",
            path.to_str().unwrap(),
        ],
    ] {
        let (ok, code, _, stderr) = run(&args);
        assert!(!ok, "{args:?} must fail");
        assert_eq!(code, Some(1), "{args:?}");
        assert!(
            stderr.contains("not a session file"),
            "{args:?} must explain why:\n{stderr}"
        );
    }
}

#[test]
fn a_jsonl_file_without_a_header_is_not_a_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("headerless.jsonl");
    std::fs::write(&path, "{\"type\":\"message\",\"id\":\"1\"}\n").expect("write");
    let (ok, code, _, stderr) = run(&[
        "session",
        "show",
        "s-jsonl",
        "--database",
        path.to_str().unwrap(),
    ]);
    assert!(!ok);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("no session header"), "stderr:\n{stderr}");
}

#[test]
fn both_backends_are_listed_together_and_tagged() {
    // A SQLite session left by an older `--storage sqlite` run must still be
    // visible next to the JSONL default; otherwise switching backends hides
    // the user's history instead of moving it.
    let dir = tempfile::tempdir().expect("tempdir");
    let sessions = dir.path().join("sessions");
    std::fs::create_dir_all(&sessions).expect("create sessions dir");
    transcript(&sessions);

    let db = sessions.join("legacy.sqlite");
    let writer = pi_session::SessionWriter::open(&db).expect("open sqlite");
    writer
        .write_header(pi_protocol::SessionEntry::Header {
            id: "legacy-id".into(),
            created_at: chrono::DateTime::parse_from_rfc3339("2026-10-13T08:00:00.000Z")
                .expect("stamp")
                .with_timezone(&chrono::Utc),
            version: "0.1.0".into(),
        })
        .expect("create session");

    let (ok, _, stdout, stderr) = run_in(dir.path(), &["session", "list"]);
    assert!(ok, "session list failed\nstderr:\n{stderr}");

    let lines = json_lines(&stdout);
    let ids: Vec<&str> = lines
        .iter()
        .map(|line| line["id"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(ids.len(), 2, "{stdout}");
    assert_eq!(lines[0]["id"], "legacy-id", "newest first: {stdout}");
    assert_eq!(lines[0]["storage"], "sqlite");
    assert_eq!(lines[1]["id"], "s-jsonl");
    assert_eq!(lines[1]["storage"], "jsonl");
}
