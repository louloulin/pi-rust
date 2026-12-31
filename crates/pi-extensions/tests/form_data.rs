//! `FormData` — the differential gate for the last half of W5.
//!
//! `tests/web_binary.rs` pinned the byte model (`Blob` / `File`); this is
//! the multimap that holds them. It is a *different* gate because the
//! failure modes are different: the binary gate is about bytes and media
//! types, and this one is about object identity, enumerability, and the
//! order a `set()` replaces in — none of which a byte comparison can see.
//!
//! # Why a fixture and not assertions
//!
//! Six rules this gate pins were wrong when written against the WebIDL
//! text, and reading the spec would have produced all six:
//!
//! * The ten prototype methods are **enumerable**. `class` method syntax
//!   alone reports all ten as non-enumerable, so `Reflect.ownKeys` and
//!   `Object.keys(FormData.prototype)` disagree with node until the
//!   methods are re-described.
//! * An instance has **no own keys and no own symbols**. Node keeps the
//!   list in a private `#state`; a symbol slot — which is how `Blob` carries
//!   its handle — would show up in `Object.getOwnPropertySymbols`.
//! * `File` identity survives `append`, but a plain `Blob` is wrapped in a
//!   fresh `File` per call, so appending one blob twice yields two objects.
//! * Three-argument `append` / `set` requires the value to be a `Blob`,
//!   while the two-argument form stringifies it. The same string is
//!   accepted in one shape and refused in the other.
//! * The iterator prototype is a **plain object** owning `next` and
//!   `Symbol.toStringTag`, chained onto the engine's `Iterator.prototype`.
//!   It has no `constructor`, and `[Symbol.iterator]` is inherited.
//! * `next`'s brand failure says `'next' called on an object that does not
//!   implement interface FormData Iterator.` — the list methods say
//!   `Illegal invocation`. Two wordings, one interface.
//!
//! `fixtures/form_data_probe.mjs` records all of it on node v24.16.0; this
//! test replays the same probe inside the host and diffs leaf by leaf, so
//! a divergence names the exact path.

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
            "pi_form_data/{}-{name}-{unique}",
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
        name: "form_data_diff",
        label: "FormData differential",
        description: "runs the FormData differential probe",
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
            source: PathBuf::from(format!("/tmp/pi_form_data/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool("form_data_diff", &json!({}).to_string())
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
/// Checked in both directions: a difference not on the list fails the test,
/// and a row here that no longer describes a real difference fails it too,
/// so an entry can neither be added quietly nor outlive the fact it was
/// written for.
const ACCEPTED: &[(&str, &str)] = &[
    // `.formData()` on `Request` / `Response` is the *parser* half of W5:
    // it needs a multipart decoder, and the corpus has 0 references to it.
    // `multer 3.1` is the replacement candidate for the abandoned
    // `multipart 0.18` (§2.23), and the row stays open until it lands.
    (
        "/uncovered/formDataBodyOnFetch",
        "W5 tail: multipart parser not built (multer 3.1 candidate)",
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
    serde_json::from_str(include_str!("fixtures/form_data_node.json")).expect("baseline parses")
}

#[test]
fn form_data_matches_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/form_data_probe.mjs"));
    let got = rt().block_on(probe("form_data_diff", &source));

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
        "FormData diverges from node at {} path(s):\n{}",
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
        "constructor",
        "prototypeKeys",
        "methods",
        "symbols",
        "instance",
        "constructorArgument",
        "conversion",
        "table",
        "mutation",
        "forEach",
        "identity",
        "filename",
        "renamedFile",
        "iterator",
        "brand",
        "uncovered",
    ] {
        assert!(
            keys.contains_key(required),
            "the recording lost `{required}`"
        );
    }
}

/// `set()` has to replace the *first* entry and drop the ones after it, and
/// the iterators have to be live views. Both are order-dependent, so a
/// hand-written case is the cheapest way to make the failure message name
/// the behaviour instead of a JSON path.
#[test]
fn set_and_iterators_keep_their_order() {
    let scratch = Scratch::new("order");
    let source = r#"
export default function (pi) {
    pi.registerTool({
        name: "order",
        label: "Order",
        description: "checks set() order and iterator liveness",
        parameters: { type: "object", properties: {} },
        execute: async () => {
            const form = new FormData();
            form.append("a", "1");
            form.append("a", "2");
            form.append("b", "3");
            form.set("a", "9");
            const live = new FormData();
            live.append("a", "1");
            const iterator = live.entries();
            const first = iterator.next();
            live.append("b", "2");
            return {
                content: [{ type: "text", text: "ok" }],
                details: {
                    set: [...form],
                    live: [first.value, iterator.next().value, iterator.next().done],
                },
            };
        },
    });
}
"#;
    let outcome = rt().block_on(async {
        let host = host_in(&scratch.as_str()).await;
        host.load(
            ExtensionEntry {
                source: PathBuf::from("/tmp/pi_form_data/order.mjs"),
                id: "order".to_string(),
                label: None,
                package_root: None,
            },
            source,
        )
        .await
        .expect("load");
        host.execute_tool("order", &json!({}).to_string())
            .await
            .expect("execute")
    });
    assert!(!outcome.is_error, "{outcome:?}");
    let details = outcome.details.expect("details");
    assert_eq!(
        details["set"],
        json!([["a", "9"], ["b", "3"]]),
        "set() must replace the first entry and drop the rest"
    );
    assert_eq!(
        details["live"],
        json!([["a", "1"], ["b", "2"], true]),
        "iterators must be live views over the list"
    );
}
