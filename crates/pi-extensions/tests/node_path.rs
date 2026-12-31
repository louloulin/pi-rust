//! `node:path` differential against real Node.
//!
//! `path` is the first `node:*` module whose implementation left
//! `runtime/prelude.mjs` for Rust (`src/runtime/builtins/path.rs`), which
//! is a transcription of Node's own `lib/path.js` rather than the
//! hand-written approximation that stood here before. A transcription is
//! only worth anything if it is checked byte for byte against the thing it
//! transcribes.
//!
//! `fixtures/path_posix_probe.mjs` is run verbatim in both places: here,
//! through a real extension that imports `node:path`, and under `node`
//! v24.16.0, which recorded `fixtures/path_posix_node.json`. As with the
//! `node:string_decoder` differential there is no accepted-divergence list.
//! The working directory is the single thing that differs between the two
//! runs, the probe erases it before recording (see its header comment), and
//! every other byte has to match.
//!
//! The three behaviours the old approximation got wrong are all in the
//! corpus, so a regression that quietly restored it would fail here:
//! `dirname("//a//")` is `"//"`, `extname("a/..")` is `""`, and
//! `relative("/a", "b")` resolves `b` against the working directory.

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
            "pi_node_path/{}-{name}-{unique}",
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

/// The probe, plus the two tools the test drives it through.
///
/// The probe is `fixtures/path_posix_probe.mjs` inlined verbatim; the named
/// import is added here rather than in the fixture so a single file can be
/// run under `node` and inside the host without either side needing a shim.
fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
import {{ join as __pi_named_join }} from "node:path";

export default function (pi) {{
    pi.registerTool({{
        name: "path_diff",
        label: "node:path differential",
        description: "runs the node:path differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: __pi_path_differential(),
        }}),
    }});
    pi.registerTool({{
        name: "path_identity",
        label: "node:path identity",
        description: "reports the shape of the published module object",
        parameters: {{ type: "object", properties: {{}} }},
        execute: (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: {{
                default_is_module: path.default === path,
                posix_is_module: path.posix === path,
                named_join_is_default_join: __pi_named_join === path.join,
                named_join_works: __pi_named_join("a", "b", "..", "c") === path.join("a", "b", "..", "c"),
                sep: path.sep,
                delimiter: path.delimiter,
            }},
        }}),
    }});
}}
"#
    )
}

/// Load the probe as an extension, run one of its tools, return `details`.
async fn probe(name: &str, source: &str) -> Value {
    let scratch = Scratch::new(name);
    let host = host_with_cwd(&scratch.as_str()).await;
    host.load(
        entry_at(name, &format!("/tmp/pi_node_path/{name}.mjs")),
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
    serde_json::from_str(include_str!("fixtures/path_posix_node.json"))
        .expect("the recorded Node baseline parses")
}

#[test]
fn node_path_matches_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/path_posix_probe.mjs"));
    let got = rt().block_on(probe("path_diff", &source));

    let mut differences = Vec::new();
    collect_differences(&expected, &got, "", &mut differences);

    assert!(
        differences.is_empty(),
        "node:path diverges from Node at {} path(s):\n{}",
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
    // any implementation, including a stub. These are the counts the probe
    // is supposed to produce, so a fixture that silently stops covering a
    // function is a test failure rather than a vacuous pass.
    let expected = recorded();
    let object = expected.as_object().expect("the baseline is an object");

    for (name, count) in [
        ("normalize", 25),
        ("dirname", 20),
        ("extname", 14),
        ("isAbsolute", 8),
        ("join", 14),
        ("resolve", 11),
        ("basename", 11),
        ("relative", 16),
        ("parse", 10),
        ("format", 18),
    ] {
        assert_eq!(
            object[name].as_array().map(Vec::len),
            Some(count),
            "the recorded case list for `{name}` changed"
        );
    }

    // The mixed-direction `relative` pair is the one whose answer depends on
    // the working directory's depth; it is recorded as `{ups, tail}` so the
    // two runs can agree on it, and it must not silently degrade to a plain
    // string.
    let mixed = object["relative"]
        .as_array()
        .expect("relative is an array")
        .iter()
        .filter(|value| value.is_object())
        .count();
    assert_eq!(mixed, 2, "mixed relative pairs must keep their `ups` shape");

    // And the three values the prelude got wrong before the port.
    assert_eq!(object["dirname"][13], json!("//"));
    assert_eq!(object["extname"][12], json!(""));
    assert_eq!(object["relative"][8]["ups"], json!(1));
}

#[test]
fn the_host_adds_the_cjs_interop_default_that_node_does_not() {
    // `import path from "node:path"` works in both places — the loader's
    // facade declares the default export — but this host *also* puts a
    // `default` key on the module object, which Node does not. That is a
    // deliberate, recorded divergence: it is what the prelude has always
    // published and CJS consumers in the ecosystem read it.
    let expected = recorded();
    assert!(
        expected.get("default_is_module").is_none(),
        "the Node baseline must not record a `default` key: it does not have one"
    );

    let source = probe_source(include_str!("fixtures/path_posix_probe.mjs"));
    let got = rt().block_on(probe("path_identity", &source));

    assert_eq!(got["default_is_module"], json!(true));
    assert_eq!(got["posix_is_module"], json!(true));
    assert_eq!(got["sep"], json!("/"));
    assert_eq!(got["delimiter"], json!(":"));
}

#[test]
fn a_named_import_links_against_the_rust_owned_facade() {
    // The module object is published by the Rust install script and the
    // named exports are assembled by the Rust facade generator, so a named
    // import is the one path that can fail even when the object is right.
    let source = probe_source(include_str!("fixtures/path_posix_probe.mjs"));
    let got = rt().block_on(probe("path_identity", &source));

    assert_eq!(got["named_join_is_default_join"], json!(true));
    assert_eq!(got["named_join_works"], json!(true));
}
