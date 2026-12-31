//! The Web-platform event globals — `Event` / `EventTarget` / `CustomEvent` /
//! `MessageEvent` — and the `AbortSignal` that is built on top of them.
//!
//! QuickJS ships none of the four, so the prelude publishes them, and the
//! installed npm corpus treats them as ambient: 640 `addEventListener`, 359
//! `removeEventListener`, 123 `dispatchEvent`, 42 `new Event(`, 21 `extends
//! EventTarget` and 8 `new CustomEvent(`. `eventsource` declares
//! `class ErrorEvent extends Event`, `undici` declares
//! `class WebSocket extends EventTarget` and `class FileReader extends
//! EventTarget`, and `linkedom` / `@mixmark-io/domino` build whole DOM trees
//! on the dispatch path.
//!
//! # Why a fixture rather than a handful of assertions
//!
//! The observable surface here is the *shape of node's implementation*, not
//! the WHATWG text: `Event.prototype.type` is an accessor whose brand check
//! rejects `Event.prototype.type.call(new CustomEvent(..))`, `capture` is part
//! of listener identity, `removeEventListener(type, fn, true)` is not the
//! capture variant, `once` removes before it calls, a listener added during
//! dispatch never joins that dispatch, and `dispatchEvent` returns
//! `!defaultPrevented`. `fixtures/web_events_probe.mjs` records all 48
//! observations under node v24.16.0; this test replays the same probe inside
//! the host and diffs the two objects leaf by leaf, so a divergence names the
//! exact path (`/abortDispatch/seen/0/targetIsSignal`).

use std::path::{Path, PathBuf};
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
            "pi_web_events/{}-{name}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn as_str(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }

    #[allow(dead_code)]
    fn path(&self) -> &Path {
        &self.0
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
/// ES module (`export function probe()`), so it also exercises the loader.
fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "web_events_diff",
        label: "Web events differential",
        description: "runs the Web-platform event differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: async (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: probe(),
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
            source: PathBuf::from(format!("/tmp/pi_web_events/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool("web_events_diff", &json!({}).to_string())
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

/// Paths this host does not match node on, each with a cause. A rule that
/// stops describing reality fails the assertion below, so the list cannot
/// quietly grow.
///
/// As of this commit the list is empty: the recording is reproduced exactly.
fn accepted_divergence(path: &str) -> Option<&'static str> {
    let _ = path;
    None
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/web_events_node.json")).expect("baseline parses")
}

#[test]
fn web_events_match_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/web_events_probe.mjs"));
    let got = rt().block_on(probe("web_events_diff", &source));

    let mut all = Vec::new();
    collect_differences(&expected, &got, "", &mut all);
    let mut differences = Vec::new();
    for (path, want, value) in all {
        match accepted_divergence(&path) {
            Some(reason) => {
                panic!("the accepted divergence `{reason}` is no longer needed: {path}")
            }
            None => differences.push((path, want, value)),
        }
    }

    assert!(
        differences.is_empty(),
        "the Web-platform events diverge from node at {} path(s):\n{}",
        differences.len(),
        differences
            .iter()
            .map(|(path, want, got)| format!("  {path}\n    node: {want}\n    host: {got}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// The recording is only meaningful if the probe actually observed node's
/// surface: an empty or truncated object would diff clean against itself.
#[test]
fn the_recording_covers_the_whole_probe() {
    let expected = recorded();
    let keys = expected.as_object().expect("recording is an object");
    assert_eq!(keys.len(), 48, "the recording lost cases");
    for required in [
        "typeof",
        "prototypeShape",
        "eventDefaults",
        "eventReceivers",
        "dispatchDuringDispatch",
        "listenerErrorsAreIsolated",
        "passiveOption",
        "abortDispatch",
        "onabortProperty",
        "throwIfAborted",
    ] {
        assert!(
            keys.contains_key(required),
            "the recording lost `{required}`"
        );
    }
}
