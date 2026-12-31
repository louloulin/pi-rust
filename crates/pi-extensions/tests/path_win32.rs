//! `node:path.win32` differential against real Node.
//!
//! `path_win32.rs` is a transcription of the `win32` object literal in Node
//! v24's `lib/path.js`, and a transcription is only worth anything if it
//! is checked against the thing it transcribes. `fixtures/
//! path_win32_probe.mjs` runs verbatim in both places: here, through a real
//! extension that imports `node:path`, and under `node` v24.16.0, which
//! recorded `fixtures/path_win32_node24.json`.
//!
//! As with the POSIX differential there is no accepted-divergence list for
//! the arithmetic — every recorded answer has to match byte for byte. The
//! two things that legitimately differ between the runs, the working
//! directory and the separators it is spelled with, are erased by the
//! probe's marker substitution before anything is compared; see that
//! file's header.
//!
//! The cases are chosen around the four root matchers rather than around
//! ordinary paths, because that is where the four disagree with each
//! other: `resolve` has no reserved-name branch, `normalize` has one plus
//! a bare-UNC early return, and `dirname` and `parse` each offset a UNC
//! root differently. A port that folded them into one matcher — which an
//! earlier draft here did — passes every ordinary path and fails these.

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
            "pi_path_win32/{}-{name}-{unique}",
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

/// The probe, plus the tool the test drives it through.
///
/// The probe is `fixtures/path_win32_probe.mjs` inlined verbatim; the
/// import and the tool registration are added here rather than in the
/// fixture so a single file runs under `node` and inside the host without
/// either side needing a shim.
fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "path_win32_diff",
        label: "node:path.win32 differential",
        description: "runs the node:path.win32 differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: __pi_path_win32_differential(),
        }}),
    }});
}}
"#
    )
}

/// Load the probe as an extension, run its tool, return `details`.
async fn probe(name: &str, source: &str) -> Value {
    let scratch = Scratch::new(name);
    let host = host_with_cwd(&scratch.as_str()).await;
    host.load(
        entry_at(name, &format!("/tmp/pi_path_win32/{name}.mjs")),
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
    serde_json::from_str(include_str!("fixtures/path_win32_node24.json"))
        .expect("the recorded Node baseline parses")
}

#[test]
fn path_win32_matches_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/path_win32_probe.mjs"));
    let got = rt().block_on(probe("path_win32_diff", &source));

    let mut differences = Vec::new();
    collect_differences(&expected, &got, "", &mut differences);

    assert!(
        differences.is_empty(),
        "node:path.win32 diverges from Node at {} path(s):\n{}",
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
    // function is a failure rather than a vacuous pass.
    let expected = recorded();
    let object = expected.as_object().expect("the baseline is an object");

    for (name, count) in [
        ("normalize", 92),
        ("dirname", 92),
        ("extname", 92),
        ("isAbsolute", 92),
        ("parse", 92),
        ("join", 27),
        ("resolve", 27),
        ("basename", 22),
        ("relative", 33),
        ("toNamespacedPath", 12),
        ("format", 19),
    ] {
        assert_eq!(
            object[name].as_array().map(Vec::len),
            Some(count),
            "the recorded case list for `{name}` changed"
        );
    }

    // The identities a package can branch on, recorded from Node.
    assert_eq!(object["win32_is_self"], json!(true));
    assert_eq!(object["posix_is_module"], json!(true));
    assert_eq!(object["posix_is_module_posix"], json!(true));
    assert_eq!(object["module_win32_is_win32"], json!(true));
    assert_eq!(object["make_long_is_to_namespaced"], json!(true));
    assert_eq!(object["sep"], json!("\\"));
    assert_eq!(object["delimiter"], json!(";"));

    // `Function.length` is observable, and `join`/`resolve` are the two that
    // would silently change it by taking a fixed arity.
    assert_eq!(object["arity"]["join"], json!(0));
    assert_eq!(object["arity"]["resolve"], json!(0));
    assert_eq!(object["arity"]["basename"], json!(2));
    assert_eq!(object["arity"]["relative"], json!(2));

    // The `resolve` fast path: node rewrites the working directory's `/` to
    // `\` *because this host is not Windows*, so on macOS the answer has no
    // drive letter. A port that skipped the flip, or that normalised the
    // working directory instead of returning it, fails on all three.
    assert_eq!(object["resolve_cwd"], json!("<CWD>"));
    assert_eq!(object["resolve_empty"], json!("<CWD>"));
    assert_eq!(object["resolve_dot"], json!("<CWD>"));

    // The four root matchers, each on the input that separates it from the
    // other three. `normalize` is the only one with the reserved-name
    // branch; `resolve` keeps the text where `normalize` prefixes it.
    let normalize = object["normalize"].as_array().expect("normalize");
    assert!(normalize.contains(&json!(".\\COM1:x")));
    assert!(normalize.contains(&json!("\\\\server\\share\\")));
    assert!(normalize.contains(&json!("C:.")));
    // The unguarded `-1` colon index: a colon-free path whose last character
    // removed is a device name is treated as one.
    assert!(normalize.contains(&json!(".\\CONx")));
    assert!(normalize.contains(&json!("xCOM1")));
    // A reserved name behind the long-path prefix keeps the prefix.
    assert!(normalize.contains(&json!("\\\\?\\COM1:\\x")));

    // `dirname` returns a bare UNC root unchanged; `parse` does not.
    let dirname = object["dirname"].as_array().expect("dirname");
    assert!(dirname.contains(&json!("\\\\server\\share")));
    let parse = object["parse"].as_array().expect("parse");
    let drive_root = parse
        .iter()
        .find(|value| value["root"] == json!("C:"))
        .expect("a `C:` case");
    // A bare drive is a root but has no component, which is the `len <= 2`
    // early exit `parse` has and `normalize` does not.
    assert_eq!(drive_root["base"], json!(""));
    assert_eq!(drive_root["dir"], json!("C:"));
    assert_eq!(drive_root["name"], json!(""));
    // And a UNC share with no tail is a root in `parse` too, unlike
    // `dirname`, which returns the path unchanged.
    let unc_root = parse
        .iter()
        .find(|value| value["root"] == json!("\\\\server\\share"))
        .expect("a bare UNC share case");
    assert_eq!(unc_root["dir"], json!("\\\\server\\share"));
    assert_eq!(unc_root["base"], json!(""));

    // `relative` is case-insensitive over the drive letter but keeps the
    // original casing in the answer, which is why `relative("C:\\a",
    // "c:\\b")` is `"..\\b"` rather than a path built from the lowercased
    // halves.
    let relative = object["relative"].as_array().expect("relative");
    assert!(relative.contains(&json!("..\\b")));
    assert!(relative.contains(&json!("..\\..\\..\\..")));
    // A mixed pair whose answer is the working directory comes back with the
    // marker in it, which is what lets the two runs agree without any depth
    // arithmetic. See the probe's header for why the POSIX probe's `{ups,
    // tail}` shape is not reachable here.
    assert!(relative.contains(&json!("<CWD>\\b")));
    assert!(
        relative.iter().all(|value| !value.is_object()),
        "no win32 `relative` case should need the depth-encoded shape"
    );

    // `format` is `_format` bound to `\\` rather than `/`, so a port that
    // reused the POSIX half answers `"C:\\a/b.txt"`. The `dir` equal to
    // `root` case is the one that decides whether a separator goes in at
    // all.
    let format = object["format"].as_array().expect("format");
    assert_eq!(format[1], json!("C:\\a\\b.txt"));
    assert_eq!(format[2], json!("C:\\a\\b.txt"));
    assert_eq!(format[0], json!("C:\\a.txt"));
}

#[test]
fn the_module_object_wires_both_flavours_together() {
    // `path.win32.posix === path.posix` and `path.win32.win32 ===
    // path.win32` are what let a package normalise a pattern against
    // whichever flavour it was handed. Getting these wrong is a silent
    // failure: every function still works, but `path.win32.posix.sep`
    // answers the wrong separator once the objects are crossed.
    let source = probe_source(include_str!("fixtures/path_win32_probe.mjs"));
    let got = rt().block_on(probe("path_win32_diff", &source));

    assert_eq!(got["win32_is_self"], json!(true));
    assert_eq!(got["posix_is_module"], json!(true));
    assert_eq!(got["posix_is_module_posix"], json!(true));
    assert_eq!(got["module_win32_is_win32"], json!(true));
    assert_eq!(got["make_long_is_to_namespaced"], json!(true));
    assert_eq!(got["sep"], json!("\\"));
    assert_eq!(got["delimiter"], json!(";"));
}
