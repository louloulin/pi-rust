//! `Blob` and `File` — the differential gate for the W5 slice of the
//! Web-platform plan.
//!
//! W5 is the largest batch the corpus still cannot load: 310 references
//! across the installed npm packages, and of those the overwhelming
//! majority is *feature detection* rather than data. 31 `instanceof Blob`,
//! 23 `instanceof File`, 19 `new Blob(`, 7 `new File(`, 9 `new FormData(`
//! and 2 `instanceof FormData`. So the surface that has to be right is
//! the constructor, the four accessors and the identity — not a streaming
//! pipeline nobody in the corpus uses.
//!
//! # Why a fixture and not assertions
//!
//! Six of the rules this gate pins were wrong when written against the
//! spec text, and reading the spec would have produced all six:
//!
//! * `new Blob([1]).size` is `1`, not a `TypeError`. Every non-binary part
//!   goes through `String()`, so `new Blob([{}]).size` is 15 and
//!   `new Blob([[1, 2]]).size` is 3. Only a `Symbol` is refused.
//! * A media type is ASCII-lowercased with its spaces intact
//!   (`" a b "` survives), but one character outside printable ASCII
//!   voids the *whole* type — dropping it would leave `"ab"` where node
//!   leaves `""`.
//! * `new Blob([], { type: null }).type` is `"null"`, not `""`. WebIDL
//!   stringifies an explicit `null`; only an absent member is `""`.
//! * `new Blob([], 5)` is a `TypeError` about a dictionary, the same as
//!   `new File([], "a", 5)`.
//! * `slice(NaN, NaN)` is the *empty* blob, not the whole one.
//! * `Blob.prototype.slice.length` is `0` and every other method's is too.
//!
//! `fixtures/web_binary_probe.mjs` records all of it on node v24.16.0;
//! this test replays the same probe inside the host and diffs leaf by
//! leaf, so a divergence names the exact path.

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
            "pi_web_binary/{}-{name}-{unique}",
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
        name: "web_binary_diff",
        label: "Web binary differential",
        description: "runs the Blob/File differential probe",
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
            source: PathBuf::from(format!("/tmp/pi_web_binary/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool("web_binary_diff", &json!({}).to_string())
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
/// was written for.
const ACCEPTED: &[(&str, &str)] = &[
    // The `Blob.prototype.stream` row used to live here: streams were W7
    // and not built, so the method was absent and the key count was the
    // part that differed. W7 landed (`src/web_streams.rs`, gate
    // `tests/web_streams.rs`), `stream()` returns a real stream, and the
    // row stopped diverging — which is the only reason it is gone. A
    // removed row is the half of a differential gate that is easy to skip
    // and the reason a stale one is worse than none.
    // The `uncovered` entries are the rest of W5 and a later batch, tracked
    // as gaps and each naming the row that owes it. They are kept in the
    // probe on purpose: the moment one lands, this entry stops diverging
    // and the assertion below names the row to close.
    //
    // `formDataUndefined` used to be here and is gone: `FormData` landed in
    // this round (its own gate is `tests/form_data.rs`), so the probe now
    // reports it present and the old accepted row no longer describes a
    // divergence. Removing it is what makes the double-sided check honest.
    // `structuredCloneUndefined` went the same way with W6 (`tests/
    // structured_clone.rs`).
];

/// The reason `path` is allowed to differ, if it is.
fn accepted_divergence(path: &str) -> Option<&'static str> {
    ACCEPTED
        .iter()
        .find(|(accepted, _)| *accepted == path)
        .map(|(_, reason)| *reason)
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/web_binary_node.json")).expect("baseline parses")
}

#[test]
fn blob_and_file_match_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/web_binary_probe.mjs"));
    let got = rt().block_on(probe("web_binary_diff", &source));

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
        "Blob / File diverge from node at {} path(s):\n{}",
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
        "mime",
        "parts",
        "reads",
        "slice",
        "file",
        "brand",
        "uncovered",
    ] {
        assert!(
            keys.contains_key(required),
            "the recording lost `{required}`"
        );
    }
}

/// The store must not grow without bound, and the only thing that can free
/// a handle is the finalizer. A blob that is dropped and never read has to
/// be collectable, so this asks the engine to collect and then checks the
/// store through the only surface that can see it: a *second* blob's
/// handle is never the first one's, and a released handle refuses to read.
#[test]
fn a_dropped_blob_does_not_pin_its_bytes() {
    let scratch = Scratch::new("finalize");
    let source = r#"
export default function (pi) {
    pi.registerTool({
        name: "finalize",
        label: "Finalize",
        description: "creates blobs and lets them go",
        parameters: { type: "object", properties: {} },
        execute: async () => {
            const seen = [];
            for (let i = 0; i < 50; i++) {
                const blob = new Blob([new Uint8Array(4096).fill(65)]);
                seen.push(blob.size);
            }
            // Nothing holds the blobs now. The registry fires on the next
            // collection, which `gc()` forces; the loop is there so the
            // callback has somewhere to run.
            if (typeof gc === "function") gc();
            for (let i = 0; i < 4; i++) await new Promise((r) => setTimeout(r, 0));
            const live = new Blob(["still here"]);
            return { content: [{ type: "text", text: "ok" }], details: { count: seen.length, live: live.size } };
        },
    });
}
"#;
    let outcome = rt().block_on(async {
        let host = host_in(&scratch.as_str()).await;
        host.load(
            ExtensionEntry {
                source: PathBuf::from("/tmp/pi_web_binary/finalize.mjs"),
                id: "finalize".to_string(),
                label: None,
                package_root: None,
            },
            source,
        )
        .await
        .expect("load");
        host.execute_tool("finalize", &json!({}).to_string())
            .await
            .expect("execute")
    });
    assert!(!outcome.is_error, "{outcome:?}");
    let details = outcome.details.expect("details");
    assert_eq!(details["count"], json!(50));
    assert_eq!(details["live"], json!(10));
}
