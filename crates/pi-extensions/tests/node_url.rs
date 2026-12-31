//! `node:url` differential against real Node.
//!
//! The second `node:*` module whose implementation moved from
//! `runtime/prelude.mjs` into Rust (`src/runtime/builtins/url.rs`). Both
//! functions are string maths — `fileURLToPath` parses a `file:` URL and
//! decodes its path, `pathToFileURL` resolves a path and percent-encodes
//! it — so the only way to know the port is a port, and not a second
//! approximation, is to compare it with Node on the same input.
//!
//! `fixtures/url_posix_probe.mjs` runs verbatim here and under `node`
//! v24.16.0, which recorded `fixtures/url_posix_node.json`. There is no
//! accepted-divergence list: the probe erases the two things that differ
//! between the runs — the working directory and the platform name inside
//! one error message — and everything else, error messages included, has
//! to match.
//!
//! What the prelude got wrong, and what the corpus pins down: a relative
//! path in `pathToFileURL` (Node resolves it, the prelude threw), the host
//! of a `file://host/...` URL (Node refuses it, the prelude kept it), a
//! malformed percent escape (Node throws `URIError`, the prelude fell back
//! to the raw text), and `.`/`..` segments (the URL parser removes them
//! before the path is read).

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
            "pi_node_url/{}-{name}-{unique}",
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

fn entry_at(id: &str, path: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: PathBuf::from(path),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

async fn host_with_cwd(cwd: &str) -> JsExtensionHost {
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

/// The probe, plus the tools the test drives it through.
fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "url_diff",
        label: "node:url differential",
        description: "runs the node:url differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: __pi_url_differential(),
        }}),
    }});
    pi.registerTool({{
        name: "url_shape",
        label: "node:url shape",
        description: "reports the shape of the published module object",
        parameters: {{ type: "object", properties: {{}} }},
        execute: (_toolCallId, _params, _signal, _onUpdate, _ctx) => {{
            const result = url.pathToFileURL("/a/b");
            return {{
                content: [{{ type: "text", text: "ok" }}],
                details: {{
                    default_is_module: url.default === url,
                    href: result.href,
                    to_string_is_href: String(result) === result.href,
                    to_json_is_href: JSON.stringify(result) === JSON.stringify(result.href),
                    is_a_real_url: result instanceof globalThis.URL,
                    pathname: result.pathname,
                    origin: result.origin,
                }},
            }};
        }},
    }});
}}
"#
    )
}

async fn probe(name: &str, source: &str) -> Value {
    let scratch = Scratch::new(name);
    let host = host_with_cwd(&scratch.as_str()).await;
    host.load(
        entry_at(name, &format!("/tmp/pi_node_url/{name}.mjs")),
        source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool(name, &json!({}).to_string())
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

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/url_posix_node.json"))
        .expect("the recorded Node baseline parses")
}

#[test]
fn node_url_matches_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/url_posix_probe.mjs"));
    let got = rt().block_on(probe("url_diff", &source));

    let mut differences = Vec::new();
    collect_differences(&expected, &got, "", &mut differences);

    assert!(
        differences.is_empty(),
        "node:url diverges from Node at {} path(s):\n{}",
        differences.len(),
        differences
            .iter()
            .map(|(path, want, got)| format!("  {path}\n    node: {want}\n    host: {got}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn the_baseline_is_not_trivially_empty() {
    // A differential against a fixture that recorded nothing would pass for
    // any implementation, including a stub.
    let expected = recorded();
    let file_url = expected["fileURLToPath"]
        .as_array()
        .expect("fileURLToPath is an array");
    let path_to_url = expected["pathToFileURL"]
        .as_array()
        .expect("pathToFileURL is an array");

    assert_eq!(file_url.len(), 63, "the fileURLToPath corpus changed");
    assert_eq!(path_to_url.len(), 38, "the pathToFileURL corpus changed");

    // Every failure code has to be represented, or a port that stopped
    // distinguishing them would still pass.
    let mut codes: Vec<&str> = file_url
        .iter()
        .filter(|case| case["ok"] == json!(false))
        .filter_map(|case| case["code"].as_str())
        .collect();
    codes.sort_unstable();
    codes.dedup();
    assert_eq!(
        codes,
        vec![
            "ERR_INVALID_FILE_URL_HOST",
            "ERR_INVALID_FILE_URL_PATH",
            "ERR_INVALID_URL",
            "ERR_INVALID_URL_SCHEME",
        ],
        "the recorded failure codes changed"
    );
    let uri_errors = file_url
        .iter()
        .filter(|case| case["name"] == json!("URIError"))
        .count();
    assert_eq!(uri_errors, 5, "the malformed-escape cases changed");

    // And the cwd-dependent cases must keep their markers, or they would
    // compare one machine's directory with another's.
    let marked = path_to_url
        .iter()
        .filter(|case| {
            case["value"]
                .as_str()
                .is_some_and(|href| href.contains("<CWD"))
        })
        .count();
    assert_eq!(marked, 5, "the cwd-dependent cases changed");
}

#[test]
fn the_host_publishes_the_cjs_interop_default_and_a_real_url_object() {
    // One recorded divergence from Node, asserted on its own rather than
    // normalised away in the differential: `url.default === url`, which
    // Node's module object does not have (the loader's facade already
    // provides the ESM default export).
    //
    // The second divergence this test used to record is gone. `pathToFileURL`
    // used to hand back `{href, toString, toJSON}` because the host had no
    // URL class of its own; now that `node:url` publishes the WHATWG `URL`
    // off the `url` crate, it hands back a real one, and the accessors below
    // are the proof — they could not have answered on the old literal.
    let source = probe_source(include_str!("fixtures/url_posix_probe.mjs"));
    let got = rt().block_on(probe("url_shape", &source));

    assert_eq!(got["default_is_module"], json!(true));
    assert_eq!(got["href"], json!("file:///a/b"));
    assert_eq!(got["to_string_is_href"], json!(true));
    assert_eq!(got["to_json_is_href"], json!(true));
    assert_eq!(got["is_a_real_url"], json!(true));
    assert_eq!(got["pathname"], json!("/a/b"));
    assert_eq!(got["origin"], json!("null"));
}
