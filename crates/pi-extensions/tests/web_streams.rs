//! `ReadableStream` / `WritableStream` / `TransformStream` — the
//! differential gate for the W7 row.
//!
//! W7 is the largest Web-platform gap the installed corpus cannot cross:
//! 54 `new ReadableStream`, 80 `getReader`, 27 `pipeThrough`, 12
//! `getWriter`, 9 `new TransformStream` and 3 `new WritableStream` across
//! 299 packages. Unlike W5, almost none of that is feature detection —
//! `hono`'s SSE writer, `undici`'s fetch body and the MCP SDK's
//! `webStandardStreamableHttp` all *build* a stream and read it, so a
//! missing or wrong-shaped `ReadableStream` is a broken request rather
//! than a skipped feature.
//!
//! # Why a fixture and not assertions
//!
//! Three of the rules this gate pins contradict the spec text, and a
//! first reading gets all three wrong:
//!
//! * `close()` does **not** discard the queue. `enqueue("a"); enqueue("b");
//!   close()` reads back `"a"` and `"b"`, and `desiredSize` afterwards is
//!   still `highWaterMark - queueSize`. Collapsing "close" into "closed"
//!   drops the chunks.
//! * A chunk is **not** cloned. `(await reader.read()).value === enqueued`
//!   is `true`, a self-referential object survives, and a symbol crosses.
//!   A serialising transport would fail all three, which is why chunks
//!   never cross the host boundary at all — see `src/web_streams.rs`.
//! * `highWaterMark` is a **double**. `2.7` stays `2.7`, `Infinity` is
//!   legal, `NaN` and negatives are `RangeError`, and `desiredSize` can
//!   go negative (`-4` for a mark of 1 and a `size()` of 5).
//!
//! `fixtures/web_streams_probe.mjs` records all of it on node v24.16.0;
//! this test replays the same probe inside the host and diffs leaf by
//! leaf, so a divergence names the exact path.
//!
//! # What is *not* pinned
//!
//! Node's own stream prototypes carry six `Symbol(nodejs.*)` /
//! `Symbol(messaging_*)` members used by its structured-clone and
//! inspection machinery. The probe therefore does not read the symbol set
//! at all: those names are how *node* streams travel between its own
//! threads, they are not part of the Web Streams surface an extension
//! calls, and reproducing them would be a claim about internals this host
//! does not have.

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

/// A unique scratch directory, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_web_streams/{}-{name}-{unique}",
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

/// The probe, plus the tool the test drives it through. The probe is a real
/// ES module (`export async function probe`), so this also exercises the
/// loader rather than a hand-built context.
fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "web_streams_diff",
        label: "Web streams differential",
        description: "runs the Web Streams differential probe",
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
            source: PathBuf::from(format!("/tmp/pi_web_streams/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool("web_streams_diff", &json!({}).to_string())
        .await
        .expect("execute probe");
    assert!(!outcome.is_error, "{outcome:?}");
    outcome.details.expect("details")
}

/// Every leaf where `got` differs from `want`, as `(path, want, got)`.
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
                    Some(other) => collect_differences(value, other, &format!("{path}/{key}"), out),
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
/// Checked in both directions: a difference not on it fails the test, and a
/// row here that no longer describes a real difference fails it too, so a
/// row can neither be added quietly nor outlive the fact it was written
/// for.
const ACCEPTED: &[(&str, &str)] = &[
    // `enqueue` on a value that is not a controller. Node reaches its
    // internal state object and reports V8's destructuring failure; this
    // host reports the WebIDL brand message instead, which is the better
    // answer and still a different string.
    (
        "/brandEnqueue/__throw",
        "node leaks its internal `controller[kState]` message; this host brands the controller",
    ),
];

/// The reason `path` is allowed to differ, if it is.
fn accepted_divergence(path: &str) -> Option<&'static str> {
    ACCEPTED
        .iter()
        .find(|(accepted, _)| *accepted == path)
        .map(|(_, reason)| *reason)
}

fn recorded() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/web_streams_node.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

/// The probe, as a string, straight off disk.
fn probe_body() -> String {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/web_streams_probe.mjs");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

#[test]
fn web_streams_match_node_leaf_for_leaf() {
    let want = recorded();
    let got = rt().block_on(probe("diff", &probe_source(&probe_body())));

    let mut differences = Vec::new();
    collect_differences(&want, &got, "", &mut differences);

    let mut unexpected = Vec::new();
    for (path, want_leaf, got_leaf) in &differences {
        if accepted_divergence(path).is_some() {
            continue;
        }
        unexpected.push(format!(
            "{path}\n    node: {want_leaf}\n    host: {got_leaf}"
        ));
    }
    assert!(
        unexpected.is_empty(),
        "{} leaf/leaves differ from node and are not on the accepted list:\n  {}",
        unexpected.len(),
        unexpected.join("\n  ")
    );
}

/// The accepted list may not keep a stale row: an entry whose path no
/// longer diverges would mean the divergence was fixed and the row was
/// left behind, which is how a gate starts rubber-stamping.
#[test]
fn every_accepted_row_still_describes_a_real_divergence() {
    let want = recorded();
    let got = rt().block_on(probe("accepted", &probe_source(&probe_body())));
    let mut differences = Vec::new();
    collect_differences(&want, &got, "", &mut differences);

    for (path, _) in ACCEPTED {
        assert!(
            differences.iter().any(|(seen, _, _)| seen == path),
            "accepted row `{path}` no longer describes a divergence; remove it"
        );
    }
}

/// The point of the W7 row: the names the plan's `PENDING` list carries
/// must be *present* now, and `host_globals.rs` moves them from there to
/// `LANDED` in the same commit. This is the half that fails if one of them
/// is renamed rather than added.
#[test]
fn the_w7_surface_is_published() {
    let source = probe_source(
        r#"
export async function probe() {
    const names = [
        "ReadableStream",
        "ReadableStreamDefaultReader",
        "ReadableStreamDefaultController",
        "WritableStream",
        "WritableStreamDefaultWriter",
        "WritableStreamDefaultController",
        "TransformStream",
        "TransformStreamDefaultController",
        "CountQueuingStrategy",
        "ByteLengthQueuingStrategy",
    ];
    const seen = {};
    for (const name of names) {
        const value = globalThis[name];
        seen[name] = typeof value === "function" ? "function" : typeof value;
    }
    return seen;
}
"#,
    );
    let got = rt().block_on(probe("surface", &source));
    let want: Value = json!({
        "ReadableStream": "function",
        "ReadableStreamDefaultReader": "function",
        "ReadableStreamDefaultController": "function",
        "WritableStream": "function",
        "WritableStreamDefaultWriter": "function",
        "WritableStreamDefaultController": "function",
        "TransformStream": "function",
        "TransformStreamDefaultController": "function",
        "CountQueuingStrategy": "function",
        "ByteLengthQueuingStrategy": "function",
    });
    assert_eq!(got, want);
}

/// A stream handle is a capability, so a forged one is refused by name
/// rather than silently reading somebody else's queue. The store is per
/// host for exactly this reason, and this is the reason that reason is not
/// just a comment.
#[test]
fn a_forged_handle_is_refused_rather_than_read() {
    let source = probe_source(
        r#"
export async function probe() {
    const stream = new ReadableStream({ start(c) { c.enqueue("a"); } });
    const rows = {};
    try {
        __pi_node_call("webStream.readable.tryRead", { handle: 999999 });
        rows.forged = "resolved";
    } catch (e) {
        rows.forged = e.name + ": " + e.message;
    }
    // A real handle still works afterwards, so the refusal is per call
    // rather than a poisoned table.
    rows.real = (await stream.getReader().read()).value;
    return rows;
}
"#,
    );
    let got = rt().block_on(probe("forged", &source));
    assert_eq!(got["real"], json!("a"));
    assert_eq!(
        got["forged"],
        json!("TypeError: The stream handle is not live in this host"),
        "a forged handle must be refused by name"
    );
}

/// The second way an unknown handle is reachable: a `FinalizationRegistry`
/// callback that already fired, or an explicit release. Refusing it must
/// not throw something the extension cannot catch as a `TypeError`.
#[test]
fn a_released_handle_is_refused_the_same_way() {
    let source = probe_source(
        r#"
export async function probe() {
    const created = __pi_node_call("webStream.readable.create", { highWaterMark: 1 });
    __pi_node_call("webStream.readable.enqueue", { handle: created.handle, value: 0, size: 1 });
    const before = __pi_node_call("webStream.readable.tryRead", { handle: created.handle });
    __pi_node_call("webStream.release", { handle: created.handle });
    const rows = { before: before.state };
    try {
        __pi_node_call("webStream.readable.tryRead", { handle: created.handle });
        rows.after = "resolved";
    } catch (e) {
        rows.after = e.name + ": " + e.message;
    }
    return rows;
}
"#,
    );
    let got = rt().block_on(probe("released", &source));
    assert_eq!(got["before"], json!("chunk"));
    assert_eq!(
        got["after"],
        json!("TypeError: The stream handle is not live in this host")
    );
}

/// A handle is refused by *side*, not just by liveness. Passing a
/// writable's handle to a readable op is a different mistake from passing
/// a dead one, and one "unknown handle" message for both would send an
/// extension looking for a lifetime bug that is not there.
#[test]
fn a_handle_is_refused_by_the_side_it_is_not() {
    let source = probe_source(
        r#"
export async function probe() {
    const rows = {};
    const writable = __pi_node_call("webStream.writable.create", { highWaterMark: 1 });
    try {
        __pi_node_call("webStream.readable.tryRead", { handle: writable.handle });
        rows.readableOpOnWritable = "resolved";
    } catch (e) {
        rows.readableOpOnWritable = e.name + ": " + e.message;
    }
    const readable = __pi_node_call("webStream.readable.create", { highWaterMark: 1 });
    try {
        __pi_node_call("webStream.writable.write", { handle: readable.handle, size: 1 });
        rows.writableOpOnReadable = "resolved";
    } catch (e) {
        rows.writableOpOnReadable = e.name + ": " + e.message;
    }
    return rows;
}
"#,
    );
    let got = rt().block_on(probe("side", &source));
    assert_eq!(
        got["readableOpOnWritable"],
        json!("TypeError: The stream handle does not name a readable stream")
    );
    assert_eq!(
        got["writableOpOnReadable"],
        json!("TypeError: The stream handle does not name a writable stream")
    );
}

/// The `webStream.` prefix is ungated because `op_capability` matches the
/// *prefix* rather than a list of ops, which is what keeps a newly added
/// op ungated without anyone remembering. The test asserts the effect: the
/// ops answer at all, where a gated prefix under a default policy would
/// still answer but a `deny_caps: [everything]` run would not.
#[test]
fn the_stream_prefix_answers_under_a_default_policy() {
    let source = probe_source(
        r#"
export async function probe() {
    const rows = {};
    const created = __pi_node_call("webStream.readable.create", { highWaterMark: 1 });
    rows.handle = typeof created.handle;
    try {
      rows.state = __pi_node_call("webStream.readable.state", { handle: created.handle }).status;
    } catch (e) {
      rows.state = e.name + ": " + e.message;
    }
    return rows;
}
"#,
    );
    let got = rt().block_on(probe("ungated", &source));
    assert_eq!(got["handle"], json!("number"));
    assert_eq!(got["state"], json!("open"));
}
