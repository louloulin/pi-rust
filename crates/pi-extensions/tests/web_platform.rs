//! The `performance` and `navigator` globals — the differential gate for
//! the W2 slice of the Web-platform plan.
//!
//! `Event` / `EventTarget` / `CustomEvent` / `MessageEvent` and
//! `AbortSignal` landed with `tests/web_events.rs`; these two are the rest
//! of the corpus-visible gap, and the only missing globals the installed
//! npm packages read as a *property* rather than construct. Measured over
//! the 13,237 `js`/`mjs`/`cjs` files under `~/.pi/agent/npm/node_modules`:
//! 162 `performance.now`, 37 `navigator.userAgent`, 7 `navigator.platform`,
//! 2 each `performance.mark` / `performance.measure`.
//!
//! # Why a fixture and not assertions
//!
//! The observable surface here is node's *implementation*, not the WHATWG
//! text, and three places where the two disagree were all found by
//! recording node rather than by reading the spec:
//!
//! * `mark()` with no name throws `ERR_MISSING_ARGS`; the spec's
//!   auto-named form does not exist in node.
//! * `measure(name, unknownMark, …)` throws a `DOMException` whose `name`
//   is `"SyntaxError"` and whose `code` is 12 — the two are visible at the
//!   same time, and an implementation that gets only one right fails.
//! * `measure` reports a missing *end* mark before a missing start mark,
//!   and lets a `duration` go negative.
//! * `performance.timeOrigin` is wall-clock milliseconds while `now()`
//!   counts from it, so the two are three orders of magnitude apart — the
//!   opposite of what "time origin" suggests.
//!
//! `fixtures/web_platform_probe.mjs` records all of it on node v24.16.0;
//! this test replays the same probe inside the host and diffs leaf by leaf,
//! so a divergence names the exact path.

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
            "pi_web_platform/{}-{name}-{unique}",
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
/// ES module (`export default function (pi)`), so it also exercises the
/// loader rather than running against a hand-built context.
fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "web_platform_diff",
        label: "Web platform differential",
        description: "runs the performance/navigator differential probe",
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
            source: PathBuf::from(format!("/tmp/pi_web_platform/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool("web_platform_diff", &json!({}).to_string())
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
/// The list is checked in both directions. A difference not on it fails the
/// test, and a row here that no longer describes a real difference fails it
/// too, so an entry can neither be added quietly nor outlive the fact it
/// was written for — which is what happens the day one of these gaps closes.
const ACCEPTED: &[(&str, &str)] = &[
    // `performance.toJSON()` on node also carries `eventLoopUtilization`
    // and `nodeTiming`, which are libuv facts about the event loop. This
    // host has no libuv and no event loop, so there is no number to
    // report; inventing zeros would be worse than omitting the keys,
    // because an extension would read `nodeTiming.duration === 0` as a
    // real measurement. The probe records the key set, so this
    // divergence is asserted rather than assumed.
    (
        "/performance/toJSONKeys/length",
        "node reports libuv nodeTiming / eventLoopUtilization; there is no event loop here",
    ),
    // node's `performance` is an `EventTarget`, so it carries five own
    // symbol slots for that event plumbing. This host's `performance` is
    // a plain object with the methods on `Performance.prototype`; there
    // are no events to dispatch to, so the slots would be empty
    // decoration. The *key count* is recorded rather than the key names,
    // because the names are node's private symbols and reading like an
    // implementation detail of a version of node rather than a fact
    // about the platform.
    (
        "/performance/ownKeys/length",
        "node's performance is an EventTarget and carries five private event symbols",
    ),
    // Each remaining one is a global this host has not implemented yet,
    // tracked as a gap by the `uncovered` block and owed by a row in
    // `docs/PLAN_PI_EXT_RUST_NATIVE.md`. They are kept in the probe on
    // purpose: the moment one lands, this entry stops diverging and the
    // panic below names the row to close.
    //
    // `formDataUndefined` used to be the third entry and is gone: `Blob`
    // / `File` landed in §5.26 and `FormData` in §5.31, so the probe now
    // reports it present. Its gate is `tests/form_data.rs`.
    // `structuredCloneUndefined` is gone too, closed by W6
    // (`tests/structured_clone.rs`).
    // Not a gap to close: node's Web Locks is a node extension with no
    // WHATWG counterpart this host could implement, and a frozen empty
    // object would be a lie about what it can do.
    (
        "/uncovered/navigatorLocksUndefined",
        "node's navigator.locks is a node extension with no counterpart here",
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
    serde_json::from_str(include_str!("fixtures/web_platform_node.json")).expect("baseline parses")
}

#[test]
fn performance_and_navigator_match_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/web_platform_probe.mjs"));
    let got = rt().block_on(probe("web_platform_diff", &source));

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
        "performance / navigator diverge from node at {} path(s):\n{}",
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
        "navigator",
        "performance",
        "marks",
        "measure",
        "timers",
        "uncovered",
    ] {
        assert!(
            keys.contains_key(required),
            "the recording lost `{required}`"
        );
    }
}
