//! `structuredClone` — the differential gate for the W6 slice of the
//! Web-platform plan.
//!
//! The algorithm itself lives in `src/structured_clone.rs`; the prelude
//! publishes only `__pi_clone_support`, a frozen table of one-line
//! constructor calls, because `rquickjs` 0.14 cannot construct an engine
//! builtin from Rust. This test is the proof that the split is invisible:
//! it runs the same probe as `fixtures/structured_clone_probe.mjs` and
//! diffs every leaf against the node v24.16.0 recording.
//!
//! # Why a fixture and not assertions
//!
//! Almost every rule this pins was the opposite of what the WebIDL text
//! suggests, and four of them would have been written wrong from the spec:
//!
//! * `structuredClone()` (no argument) is a `TypeError` but
//!   `structuredClone(undefined)` is a legal clone. A typed parameter
//!   cannot tell the two apart, which is why the global takes a rest list.
//! * `options` may be `null` while `options.transfer` may not: only an
//!   `undefined` transfer list is absent.
//! * A `Map` is a valid transfer list and a string is not, so the check is
//!   WebIDL's sequence conversion and not "is iterable".
//! * The word in `… could not be cloned.` is V8's
//!   `Object::NoSideEffectsToMaybeString`: `#<Map>` for a map, `[object
//!   Array]` for an array, `TypeError: x` for an error. `String(value)`
//!   and `Object.prototype.toString.call(value)` both answer some of those
//!   and neither answers all.
//!
//! `fixtures/structured_clone_probe.mjs` records the whole surface on
//! node; this test replays it inside the host and names the exact path of
//! any divergence.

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
            "pi_structured_clone/{}-{name}-{unique}",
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

/// The probe, plus the tool the test drives it through.
fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "structured_clone_diff",
        label: "Structured clone differential",
        description: "runs the structuredClone differential probe",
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
            source: PathBuf::from(format!("/tmp/pi_structured_clone/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool("structured_clone_diff", &json!({}).to_string())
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
/// The list is checked in both directions: a difference not on it fails the
/// test, and a row here that no longer describes a real difference fails it
/// too, so an entry can neither be added quietly nor outlive the fact it
/// was written for.
const ACCEPTED: &[(&str, &str)] = &[
    // node hands back a second `SharedArrayBuffer` over the same memory, so
    // a write through the clone is visible through the original. This host
    // copies the bytes instead: sharing engine memory across a clone would
    // mean the two objects owning one allocation, which the safe API here
    // cannot express. The bytes themselves match, and that is what an
    // extension can read; only aliasing differs.
    (
        "/buffers/sharedArrayBuffer/aliasesSource",
        "node shares the SAB backing store; this host copies the bytes",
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
    serde_json::from_str(include_str!("fixtures/structured_clone_node.json"))
        .expect("baseline parses")
}

#[test]
fn structured_clone_matches_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/structured_clone_probe.mjs"));
    let got = rt().block_on(probe("structured_clone_diff", &source));

    let mut all = Vec::new();
    collect_differences(&expected, &got, "", &mut all);
    let mut differences = Vec::new();
    let mut honored: Vec<&str> = Vec::new();
    for (path, want, value) in &all {
        match accepted_divergence(path) {
            Some(_) => honored.push(path),
            None => differences.push((path.clone(), want.clone(), value.clone())),
        }
    }

    assert!(
        differences.is_empty(),
        "structuredClone diverges from node at {} path(s):\n{}",
        differences.len(),
        differences
            .iter()
            .map(|(path, want, got)| format!("  {path}\n    node: {want}\n    host: {got}"))
            .collect::<Vec<_>>()
            .join("\n")
    );

    for (path, reason) in ACCEPTED {
        assert!(
            honored.contains(path),
            "the accepted divergence `{reason}` is no longer needed: {path}"
        );
    }
}

/// The recording is only meaningful if the probe actually observed node's
/// surface: an empty or truncated object would diff clean against itself.
#[test]
fn the_recording_covers_the_whole_probe() {
    let expected = recorded();
    let keys = expected.as_object().expect("recording is an object");
    for required in [
        "types",
        "shape",
        "descriptor",
        "arguments",
        "options",
        "identity",
        "primitives",
        "symbols",
        "functions",
        "proxies",
        "uncloneable",
        "unsupported",
        "objects",
        "arrays",
        "builtins",
        "buffers",
        "transfer",
        "errors",
        "binary",
        "depth",
    ] {
        assert!(
            keys.contains_key(required),
            "the recording lost `{required}`"
        );
    }
}
