//! Cross-implementation read of the default session backend: a JSONL
//! transcript written by [`pi_coding_agent::session_store::jsonl::JsonlWriter`]
//! is parsed by `scripts/verify-upstream-jsonl.mjs`, which applies upstream's
//! own loader rules from `packages/coding-agent/src/core/session-manager.ts`.
//!
//! The test is a real `node` subprocess on purpose. A Rust assertion would
//! only prove the writer and the reader agree with each other; this proves the
//! *file* is upstream-compatible. Node is required and the test fails loudly
//! when it is missing.

use std::path::{Path, PathBuf};
use std::process::Command;

use pi_coding_agent::session_store::jsonl::JsonlWriter;
use pi_coding_agent::session_store::{session_file_name, SessionHeader, StorageKind};
use pi_protocol::{
    AssistantMessage, Content, Message, Role, SessionEntry, StopReason, TextContent, ToolCall,
    ToolResult, Usage,
};
use tempfile::TempDir;

fn verify_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/verify-upstream-jsonl.mjs")
}

/// A session directory laid out the way upstream's `safePath` does it: the
/// parent of the file is `--<encoded cwd>--`, and the file is named
/// `<ISO with : and . replaced by ->_<id>.jsonl`.
fn project_dir(root: &Path, cwd: &str) -> PathBuf {
    let encoded = cwd
        .trim_start_matches(['/', '\\'])
        .replace(['/', '\\', ':'], "-");
    root.join(format!("--{encoded}--"))
}

fn run_node(path: &Path) -> serde_json::Value {
    let output = Command::new("node").arg(verify_script()).arg(path).output();
    let output = match output {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => panic!(
            "`node` is required for the cross-implementation test; \
             install Node 22+ and re-run"
        ),
        Err(error) => panic!("failed to run node: {error}"),
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "node verify-upstream-jsonl.mjs failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    println!("{stdout}");
    serde_json::from_str(&stdout).expect("script prints a JSON report")
}

#[test]
fn node_reads_a_rust_written_jsonl_session() {
    let root = TempDir::with_prefix("pi-jsonl-node-compat-").expect("tempdir");
    let cwd = "/repo/sub dir";
    let dir = project_dir(root.path(), cwd);
    std::fs::create_dir_all(&dir).expect("mkdir");

    let session_id = "1f0c9a3e-2b41-4c8f-9a7d-0e5b6c8d1a23";
    let timestamp = "2026-10-13T07:55:12.345Z";
    let path = dir.join(session_file_name(StorageKind::Jsonl, timestamp, session_id));

    let header = SessionHeader {
        timestamp: timestamp.to_string(),
        ..SessionHeader::new(session_id.to_string(), Path::new(cwd))
    };
    let mut writer = JsonlWriter::create(&path, &header).expect("create");
    for entry in [
        SessionEntry::UserMessage(Message {
            role: Role::User,
            content: vec![Content::text("hello from rust")],
            model: None,
        }),
        // The assistant message carries the tool call *inside* `content`,
        // which is where upstream keeps it: the script checks the pairing
        // between this block and the tool result two entries down.
        SessionEntry::AssistantMessage(AssistantMessage {
            model: "faux/faux-model".into(),
            content: vec![
                Content::Text(TextContent {
                    text: "calling a tool".into(),
                }),
                Content::ToolCall(ToolCall {
                    id: "call-1".into(),
                    name: "bash".into(),
                    arguments: serde_json::json!({"cmd": "echo hi"}),
                }),
            ],
            stop_reason: StopReason::ToolUse,
            usage: Usage {
                input: 5,
                output: 2,
                cache_read: 3,
                cache_write: 1,
                total: 11,
                ..Usage::default()
            },
            error_message: None,
        }),
        SessionEntry::ToolResult(ToolResult {
            tool_call_id: "call-1".into(),
            content: Box::new(Content::text("ok\n")),
            is_error: false,
            details: Some(serde_json::json!({"exitCode": 0})),
            added_tool_names: None,
            images: Vec::new(),
        }),
        SessionEntry::Compaction {
            summary: "## Goal\ndone".into(),
            retained_tail: vec![Message {
                role: Role::User,
                content: vec![Content::text("kept")],
                model: None,
            }],
            tokens_before: 2048,
            usage: None,
            details: None,
        },
        SessionEntry::Extension {
            extension: "session".into(),
            kind: "session_name".into(),
            payload: serde_json::json!({"name": "demo run"}),
        },
        SessionEntry::Extension {
            extension: "demo".into(),
            kind: "marker".into(),
            payload: serde_json::json!({"k": 1}),
        },
    ] {
        writer.append(&entry).expect("append");
    }
    drop(writer);

    let report = run_node(&path);

    // Header: the exact shape `SessionManager.newSession` writes.
    assert_eq!(report["header"]["type"], "session");
    assert_eq!(report["header"]["version"], 3);
    assert_eq!(report["header"]["id"], session_id);
    assert_eq!(report["header"]["timestamp"], timestamp);
    assert_eq!(report["header"]["cwd"], cwd);

    // Entry tree: linear chain, every line accounted for.
    assert_eq!(report["skippedLines"], 0);
    let types: Vec<&str> = report["entryTypes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        vec![
            "message",
            "message",
            "message",
            "compaction",
            "session_info",
            "custom"
        ]
    );
    assert_eq!(
        report["messageRoles"],
        serde_json::json!(["user", "assistant", "toolResult"])
    );

    // Directory and file naming are part of the contract: upstream discovers
    // sessions by scanning `sessions/--<encoded cwd>--/`.
    assert_eq!(report["safePath"], "--repo-sub dir--");
}

#[test]
fn node_rejects_a_session_with_a_broken_parent_chain() {
    // The negative half of the check: a transcript whose ids do not chain
    // parses as JSON but is not a valid upstream tree. Proving the script
    // catches it keeps the positive test above meaningful.
    let root = TempDir::with_prefix("pi-jsonl-node-bad-").expect("tempdir");
    let path = root.path().join("2026-10-13T07-55-12-345Z_sess-1.jsonl");
    std::fs::write(
        &path,
        concat!(
            r#"{"type":"session","version":3,"id":"sess-1","timestamp":"2026-10-13T07:55:12.345Z","cwd":"/repo"}"#,
            "\n",
            r#"{"type":"message","id":"1","parentId":null,"timestamp":"2026-10-13T07:55:13.000Z","message":{"role":"user","content":"hi"}}"#,
            "\n",
            // parentId 99 does not exist: an orphan, which upstream's
            // getTree() would drop.
            r#"{"type":"message","id":"2","parentId":"99","timestamp":"2026-10-13T07:55:14.000Z","message":{"role":"user","content":"hi"}}"#,
            "\n",
        ),
    )
    .expect("write");

    let output = Command::new("node")
        .arg(verify_script())
        .arg(&path)
        .output()
        .expect("run node");
    assert!(
        !output.status.success(),
        "script accepted a broken parent chain"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("breaks the chain"),
        "unexpected diagnostic: {stderr}"
    );
}
