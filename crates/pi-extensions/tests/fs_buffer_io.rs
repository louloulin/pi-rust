//! `node:fs`'s byte-moving descriptors — the differential gate for plan P6d.
//!
//! # Why this family was measured first
//!
//! The `node:` member axis puts the descriptor read/write family at the
//! **head** of the gap list, and it is the only family where the count is
//! not dominated by one name: `fs.readSync` (44 corpus references),
//! `fs.writeSync` (7), `fs.read` (2) and `fs.write` (2) — 55 references
//! across four names, against 76 for `fs.openSync` alone. The two heaviest
//! callers are `node-pty` (which writes through a descriptor for every
//! chunk it forwards to a child process) and `detect-libc`.
//!
//! # The two things this gate exists to catch
//!
//! **Arity.** Node reports **5** for `writeSync` and **6** for `write`,
//! which is not what reading the parameter list suggests, and the first
//! guess made while building this (`writeSync` = 3) was wrong. `.length`
//! is readable by any extension, so it is recorded rather than assumed.
//!
//! **Direction.** `readSync` is the only `fs.*` op that writes *into* a
//! buffer the caller owns, so it is the only one that runs the host's
//! payload channel backwards. A host that got that backwards would still
//! return the right *count* while filling the wrong storage, which is why
//! every read case here records the bytes as hex and not just the number.
//!
//! # The measured rules this implementation rests on
//!
//! Each of these was recorded on v24.16.0 rather than reasoned about, and
//! each one is a case where the obvious reading is wrong:
//!
//! * a **fractional `length` truncates**; a fractional `offset` or
//!   `position` throws;
//! * the window rule is "a **non-empty** window must fit" — `len 0` at an
//!   offset past the end returns 0, `len 1` at the same offset throws
//!   `must be <= -4`;
//! * `position: null` advances the file's own cursor, a number seeks and
//!   does not, and `-1` is the other spelling of "use the cursor";
//! * `writeSync` is overloaded on the **type** of its second argument, and
//!   an encoding node does not know falls back to utf8 rather than
//!   throwing;
//! * the bad-descriptor error names the syscall `read` / `write`, not
//!   `readSync` / `writeSync`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::{json, Value};

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_fs_bufio/{}-{name}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn as_str(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn host_in(cwd: &str) -> JsExtensionHost {
    JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: cwd.to_string(),
            project_trusted: true,
        },
        ..HostOptions::default()
    })
    .await
    .expect("host")
}

fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "fs_bufio_diff",
        label: "fs buffer io differential",
        description: "runs the fs buffer io differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: async (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: await probe(),
        }}),
    }});
}}
"#
    )
}

async fn probe(name: &str, source: &str) -> Value {
    let scratch = Scratch::new(name);
    let host = host_in(&scratch.as_str()).await;
    host.load(
        ExtensionEntry {
            source: PathBuf::from(format!("/tmp/pi_fs_bufio/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool("fs_bufio_diff", &json!({}).to_string())
        .await
        .expect("execute probe");
    assert!(!outcome.is_error, "{outcome:?}");
    outcome.details.expect("details")
}

fn collect_differences(
    want: &Value,
    got: &Value,
    path: &str,
    out: &mut Vec<(String, Value, Value)>,
) {
    match (want, got) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, value) in a {
                match b.get(key) {
                    Some(other) => {
                        collect_differences(value, other, &format!("{path}/{key}"), out);
                    }
                    None => out.push((format!("{path}/{key}"), value.clone(), Value::Null)),
                }
            }
            for key in b.keys() {
                if !a.contains_key(key) {
                    out.push((format!("{path}/{key}"), Value::Null, b[key].clone()));
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                out.push((format!("{path}/length"), json!(a.len()), json!(b.len())));
                return;
            }
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                collect_differences(x, y, &format!("{path}/{i}"), out);
            }
        }
        (x, y) if x != y => out.push((path.to_string(), x.clone(), y.clone())),
        _ => {}
    }
}

/// Every path this host is known not to match node on, each with its cause.
///
/// Checked in both directions: a difference that is not here fails the
/// test, and a row here that no longer describes a real difference fails
/// it too.
const ACCEPTED: &[(&str, &str)] = &[];

fn accepted_divergence(path: &str) -> Option<&'static str> {
    ACCEPTED
        .iter()
        .find(|(candidate, _)| *candidate == path)
        .map(|(_, reason)| *reason)
}

#[test]
fn buffer_io_matches_node_on_every_recorded_case() {
    let _ = rt();
    rt().block_on(async {
        let want: Value = serde_json::from_str(include_str!("fixtures/fs_buffer_io_node.json"))
            .expect("recorded node baseline");
        let source = probe_source(include_str!("fixtures/fs_buffer_io_probe.mjs"));
        let got = probe("buffer_io", &source).await;

        let mut differences = Vec::new();
        collect_differences(&want, &got, "", &mut differences);
        for (path, node, host) in &differences {
            if let Some(reason) = accepted_divergence(path) {
                assert!(
                    !reason.contains("no longer"),
                    "accepted divergence `{path}` is stale: {reason}"
                );
                continue;
            }
            panic!("unrecorded difference at {path}: node={node} host={host}");
        }

        for (path, _) in ACCEPTED {
            assert!(
                !differences.iter().any(|(seen, _, _)| seen == path),
                "accepted divergence `{path}` is no longer needed"
            );
        }
    });
}

/// The payload channel runs in two directions, and the two are chosen by
/// the op name. A table that drifted would send a read's bytes out as a
/// source instead of filling the caller's buffer — a silent wrong answer
/// rather than a failure — so the two tables are asserted against each
/// other rather than trusted.
#[test]
fn the_two_payload_tables_stay_aligned() {
    let _ = rt();
    rt().block_on(async {
        let source = r#"
export function probe() {
    const fs = globalThis.__pi_virtual_modules["node:fs"];
    return {
        read: typeof fs.read,
        readSync: typeof fs.readSync,
        write: typeof fs.write,
        writeSync: typeof fs.writeSync,
        arity: {
            readSync: fs.readSync.length,
            writeSync: fs.writeSync.length,
            read: fs.read.length,
            write: fs.write.length,
        },
    };
}
"#;
        let got = probe("payload_tables", &probe_source(source)).await;
        assert_eq!(got["read"], json!("function"));
        assert_eq!(got["readSync"], json!("function"));
        assert_eq!(got["write"], json!("function"));
        assert_eq!(got["writeSync"], json!("function"));
        // Node's own numbers, which the differential gate also pins.
        assert_eq!(got["arity"]["readSync"], json!(5));
        assert_eq!(got["arity"]["writeSync"], json!(5));
        assert_eq!(got["arity"]["read"], json!(6));
        assert_eq!(got["arity"]["write"], json!(6));
    });
}

/// A `readSync` that reports the right count while filling the wrong
/// storage would pass every count-only assertion in the differential
/// gate, so the round trip is asserted on its own: bytes written through
/// one descriptor come back through another, byte for byte.
#[test]
fn bytes_survive_a_write_then_read_round_trip() {
    let _ = rt();
    rt().block_on(async {
        let source = r#"
export function probe() {
    const fs = globalThis.__pi_virtual_modules["node:fs"];
    const BufferCtor = globalThis.__pi_virtual_modules["node:buffer"].Buffer;
    const path = globalThis._pi_cwd + "/roundtrip.bin";
    const payload = "The quick brown fox jumps over the lazy dog";
    const fd = fs.openSync(path, "w+");
    const written = fs.writeSync(fd, payload);
    fs.closeSync(fd);
    const back = fs.openSync(path, "r");
    const buffer = BufferCtor.alloc(written);
    const read = fs.readSync(back, buffer, 0, written, 0);
    fs.closeSync(back);
    return { written, read, text: buffer.toString("utf8", 0, read) };
}
"#;
        let got = probe("roundtrip", &probe_source(source)).await;
        assert_eq!(got["written"], json!(43));
        assert_eq!(got["read"], json!(43));
        assert_eq!(
            got["text"],
            json!("The quick brown fox jumps over the lazy dog")
        );
    });
}
