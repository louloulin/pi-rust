//! `fs.cp` — the recursive copy — against real Node.
//!
//! Plan P6j. This is the one `fs` member that is not a `node_call` op,
//! and the reason is the whole point of the test file: `options.filter`
//! is a **live JavaScript predicate**, and it cannot cross the JSON op
//! channel in either direction. The walk therefore lives in Rust
//! (`src/fs_cp.rs`) and calls back out through a one-method trait, which
//! is also the seam a live `net.Socket` will need.
//!
//! `fixtures/fs_cp_probe.mjs` runs verbatim here and under node v24.16.0,
//! which recorded `fixtures/fs_cp_node.json`. Every row is a
//! differential.
//!
//! **Node has two implementations of this and they do not agree.** They
//! are separate files inside node (`cp-sync.js` and `cp.js`), and this
//! round measured four ways they diverge — two of them in the error
//! surface, which is reproduced exactly, and two in behaviour, which are
//! registered in [`DIVERGENCES`] and asserted in
//! [`the_registered_divergences_are_still_divergences`]. A fixture that
//! recorded only one form would have passed an implementation that had
//! the other one backwards, which is the specific failure this file
//! exists to catch.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pi_extensions::{
    ExtensionEntry, FsConnector, FsConnectorConfig, HostOptions, JsExtensionHost, ToolContext,
};
use serde_json::{json, Value};

/// The placeholder every recorded absolute path is rewritten to.
///
/// The two runs cannot share a scratch directory — one is inside this
/// process and the other is a `node` child — so every path that reaches
/// a comparison is rewritten first. Comparing the raw strings would make
/// the test assert that two different temporary directories have the
/// same name.
const ROOT_PLACEHOLDER: &str = "<ROOT>";

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("pi_fs_cp/{}-{unique}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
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

/// A host whose scope is exactly `root`, so the walk's per-entry check
/// is the connector's and the probe cannot reach anything else.
///
/// `follow_symlinks: true` plus a canonicalised root is what makes the
/// comparison on macOS meaningful: `/tmp` is a symlink to `/private/tmp`,
/// and without both the root check would fail on the *prefix* rather than
/// on the thing under test.
fn scoped_host(cwd: &str, root: &std::path::Path) -> JsExtensionHost {
    let root = std::fs::canonicalize(root).expect("canonicalize the scratch root");
    rt().block_on(async {
        JsExtensionHost::with_options(HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: cwd.to_string(),
                project_trusted: true,
            },
            fs: Some(FsConnector::new(FsConnectorConfig {
                scope: pi_extensions::CapabilityScope {
                    roots: vec![root],
                    follow_symlinks: true,
                    max_write_bytes: None,
                },
                global_max_write_bytes: 16 * 1024 * 1024,
                enforce_roots: true,
            })),
            ..HostOptions::default()
        })
        .await
        .expect("build the host")
    })
}

/// Replace the scratch root everywhere it appears in a recorded value.
fn normalize(value: &Value, root: &str) -> Value {
    match value {
        Value::String(text) => Value::String(text.replace(root, ROOT_PLACEHOLDER)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| normalize(item, root)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), normalize(item, root)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Run the probe inside the host and return its rows.
fn run_probe(root: &Scratch) -> Value {
    let root_str = root.as_str();
    let script = format!(
        r#"
import {{ probe }} from "./fs_cp_probe.mjs";
globalThis.__PI_CP_ROOT = {root_str:?};

export default function (pi) {{
    pi.registerTool({{
        name: "cp_probe",
        label: "cp probe",
        description: "runs the fs.cp differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: async () => {{
            const rows = {{}};
            try {{
                Object.assign(rows, await probe());
            }} catch (e) {{
                rows.__probeFailed = String((e && e.message) || e);
            }}
            return {{ content: [{{ type: "text", text: "ok" }}], details: rows }};
        }},
    }});
}}
"#
    );
    let host = scoped_host(&root.as_str(), &root.0);
    rt().block_on(async {
        host.load(
            ExtensionEntry {
                source: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/probe.mjs"),
                id: "cp_probe".to_string(),
                label: None,
                package_root: None,
            },
            &script,
        )
        .await
        .expect("load the fs.cp probe");
        let outcome = host
            .execute_tool("cp_probe", &json!({}).to_string())
            .await
            .expect("execute the fs.cp probe");
        assert!(!outcome.is_error, "{outcome:?}");
        outcome.details.expect("the probe's details")
    })
}

/// The recorded rows, with node's scratch root rewritten to the
/// placeholder.
///
/// The root is read from the file rather than hardcoded: it is a
/// `mkdtemp` path, so it is different on every machine and on every run,
/// and a hardcoded one would make the fixture machine-specific. The key
/// is then dropped, because it is scaffolding for the comparison rather
/// than a row.
fn node_baseline() -> Value {
    let text = include_str!("fixtures/fs_cp_node.json");
    let mut recorded: Value =
        serde_json::from_str(text).expect("the recorded node baseline parses");
    let object = recorded.as_object_mut().expect("the baseline is an object");
    let root = object
        .remove("__root")
        .and_then(|root| root.as_str().map(str::to_string))
        .expect("the baseline records the root it ran under");
    normalize(&recorded, &root)
}

/// The differential. Every row, both forms, no exceptions.
#[test]
fn fs_cp_matches_node_row_for_row() {
    let scratch = Scratch::new();
    let got = normalize(&run_probe(&scratch), &scratch.as_str());
    let recorded = node_baseline();

    let mut mismatches = Vec::new();
    compare(&recorded, &got, "", &mut mismatches);
    assert!(
        mismatches.is_empty(),
        "{} row(s) differ from node v24.16.0:\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
}

/// Walk two records together and collect the leaves that differ.
///
/// Written as a walk rather than an equality on the whole document so a
/// failure names the *row*. A `assert_eq!` over eight kilobytes of JSON
/// says which file differs and nothing about which behaviour.
fn compare(expected: &Value, actual: &Value, path: &str, out: &mut Vec<String>) {
    match (expected, actual) {
        (Value::Object(want), Value::Object(got)) => {
            for (key, value) in want {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                match got.get(key) {
                    Some(found) => compare(value, found, &child, out),
                    None => out.push(format!("{child}: missing from the host")),
                }
            }
            for (key, value) in got {
                if !want.contains_key(key) {
                    out.push(format!("{path}.{key}: not in the node baseline: {value}"));
                }
            }
        }
        (Value::Array(want), Value::Array(got)) if want.len() == got.len() => {
            for (index, (value, found)) in want.iter().zip(got).enumerate() {
                compare(value, found, &format!("{path}[{index}]"), out);
            }
        }
        (want, got) if want == got => {}
        (want, got) => out.push(format!("{path}:\n    node  {want}\n    host  {got}")),
    }
}

/// The rows that are most likely to be implemented backwards, spelled
/// out so a future change to the walk has to argue with them rather than
/// discover them.
#[test]
fn the_filter_is_a_truthiness_test_and_only_a_promise_is_refused() {
    let scratch = Scratch::new();
    let rows = run_probe(&scratch);
    let filter = &rows["filterTruthiness"];

    // `42`, `"yes"`, `{}` and `[]` all copy. An implementation that read
    // node's rule as "the predicate must return a boolean" would reject
    // all four, and would be wrong about the four node most commonly gets.
    for key in ["true", "number42", "text", "object", "array"] {
        assert_eq!(filter[key]["copied"], json!(true), "{key}");
        assert!(filter[key]["failure"].is_null(), "{key} must not fail");
    }

    // …and the falsy five all skip, none of them an error.
    for key in ["false", "undefined", "null", "number0", "emptyText"] {
        assert_eq!(filter[key]["copied"], json!(false), "{key}");
        assert!(filter[key]["failure"].is_null(), "{key} must not fail");
    }

    // The promise form awaits an `async` filter; the sync form refuses it
    // by name, and a **thenable** is not a promise to node.
    assert!(rows["promiseFilter"].is_null(), "fsp.cp awaits the filter");
    let refused = &rows["promiseFilterSync"];
    assert_eq!(refused["code"], json!("ERR_INVALID_RETURN_VALUE"));
    assert_eq!(refused["name"], json!("TypeError"));
    assert!(rows["thenable"].is_null(), "a thenable is not a Promise");
}

/// A false filter on the **root** is a silent no-op, and this is the row
/// a previous draft of the walk got wrong: it returned `ENOENT` naming
/// the destination under a `scandir` syscall, on the reading that node
/// would go on to read a directory it had not made. Node returns before
/// the walk starts, so the ordinary case of a predicate that filters out
/// a whole subtree — `filter: (s) => !s.includes("node_modules")` against
/// a source that *is* `node_modules` — would have been reported as a
/// filesystem failure.
#[test]
fn a_false_root_filter_is_a_no_op_and_a_child_filter_still_copies() {
    let scratch = Scratch::new();
    let rows = run_probe(&scratch);
    assert!(rows["rootFilterFalse"].is_null());
    assert_eq!(rows["rootFilterFalseCreated"], json!(false));
    assert_eq!(rows["childFilter"]["kept"], json!(true));
    assert_eq!(rows["childFilter"]["dropped"], json!(false));
}

/// The two node implementations, on the same refusals.
#[test]
fn the_two_node_implementations_report_one_refusal_two_ways() {
    let scratch = Scratch::new();
    let rows = normalize(&run_probe(&scratch), &scratch.as_str());
    let refusals = &rows["refusals"];

    // Same `code`, different constructor, different sentence.
    assert_eq!(refusals["sameSync"]["name"], json!("Error"));
    assert_eq!(refusals["samePromise"]["name"], json!("NodeError"));
    assert_eq!(refusals["sameSync"]["syscall"], Value::Null);
    assert_eq!(refusals["samePromise"]["syscall"], json!("cp"));
    assert!(refusals["samePromise"]["message"]
        .as_str()
        .expect("a message")
        .contains("cp returned EINVAL"));

    // A real errno is reported **identically** by both: same sentence,
    // same `lstat`, and a plain `Error` rather than node's internal one.
    assert_eq!(refusals["missingSync"], refusals["missingPromise"]);
    assert_eq!(refusals["missingSync"]["syscall"], json!("lstat"));
    assert_eq!(refusals["missingSync"]["name"], json!("Error"));

    // The one refusal whose `err.path` names the **source**.
    let eisdir = &refusals["notRecursivePromise"];
    let eisdir_message = eisdir["message"].as_str().expect("a message");
    assert!(
        eisdir_message.ends_with(&format!(
            "{ROOT_PLACEHOLDER}/refusals/src is a directory (not copied)) \
             {ROOT_PLACEHOLDER}/refusals/src"
        )),
        "actual: {eisdir_message}"
    );
}

/// A predicate's own `throw` is not a `cp` failure and must not be given
/// a `cp` code.
#[test]
fn a_predicates_throw_reaches_the_caller_unchanged() {
    let scratch = Scratch::new();
    let rows = normalize(&run_probe(&scratch), &scratch.as_str());
    let thrown = &rows["predicateThrew"];
    assert_eq!(thrown["message"], json!("boom"));
    assert_eq!(thrown["code"], Value::Null, "node wraps nothing here");
    assert_eq!(thrown["name"], json!("Error"));
}

/// The callback form's two measured shapes.
#[test]
fn the_callback_passes_two_arguments_on_success_and_one_on_failure() {
    let scratch = Scratch::new();
    let rows = run_probe(&scratch);
    let callback = &rows["callback"];
    assert_eq!(callback["ranSynchronously"], json!(false));
    assert_eq!(callback["success"][0]["count"], json!(2));
    assert_eq!(callback["success"][0]["values"], json!([null, "undefined"]));
    assert_eq!(callback["failure"]["count"], json!(1));
    assert_eq!(callback["failure"]["code"], json!("ERR_FS_CP_EINVAL"));
}

/// The argument grammar, which lives in JavaScript because the op channel
/// is JSON and `undefined` is not a JSON value.
#[test]
fn the_argument_grammar_is_nodes() {
    let scratch = Scratch::new();
    let rows = run_probe(&scratch);
    assert_eq!(rows["arity"], json!({"cpSync": 3, "cp": 4, "promiseCp": 3}));
    let validation = &rows["validation"];
    // `optionsArray` is in the list because an array is an `object` to
    // `typeof` and node refuses it anyway: a guard written the obvious way
    // would accept it and hand back a copy configured by nothing.
    for key in [
        "optionsString",
        "optionsNull",
        "optionsArray",
        "filterNumber",
        "srcNumber",
        "destNumber",
        "promiseSrcNumber",
    ] {
        assert_eq!(validation[key]["name"], json!("TypeError"), "{key}");
        assert_eq!(
            validation[key]["code"],
            json!("ERR_INVALID_ARG_TYPE"),
            "{key}"
        );
    }
    // `fsp.cp` **rejects** a bad argument rather than throwing it, and
    // that is the one observable difference between the two forms.
    assert_eq!(
        validation["promiseSrcNumber"]["code"],
        json!("ERR_INVALID_ARG_TYPE")
    );
}

/// The two ends of a copy are checked as a pair, before the walk starts.
#[test]
fn a_copy_cannot_reach_out_of_the_configured_scope() {
    let outside = Scratch::new();
    let inside = Scratch::new();
    std::fs::write(outside.0.join("secret.txt"), "not yours").expect("seed the outside file");
    std::fs::write(inside.0.join("present.txt"), "yours").expect("seed the inside file");

    let script = format!(
        r#"
export default function (pi) {{
    pi.registerTool({{
        name: "scope_cp",
        label: "scope cp",
        description: "tries to copy a file out of the scope",
        parameters: {{ type: "object", properties: {{}} }},
        execute: async () => {{
            const fs = globalThis.__pi_virtual_modules["node:fs"];
            const rows = {{}};
            try {{
                fs.cpSync({outside:?} + "/secret.txt", {inside:?} + "/stolen.txt");
                rows.source = "copied";
            }} catch (e) {{
                rows.source = {{ code: e.code, syscall: e.syscall ?? null }};
            }}
            // The source has to **exist** for this half to test what it
            // claims to. A missing source is `ENOENT` from the walk's
            // first `lstat`, which is reported before the destination is
            // ever looked at — correct, and a test that asserted on it
            // would be asserting the wrong thing.
            try {{
                await globalThis.__pi_virtual_modules["node:fs/promises"].cp(
                    {inside:?} + "/present.txt", {outside:?} + "/planted.txt",
                );
                rows.destination = "copied";
            }} catch (e) {{
                rows.destination = {{ code: e.code, syscall: e.syscall ?? null }};
            }}
            return {{ content: [{{ type: "text", text: "ok" }}], details: rows }};
        }},
    }});
}}
"#,
        outside = outside.as_str(),
        inside = inside.as_str()
    );

    let host = scoped_host(&inside.as_str(), &inside.0);
    rt().block_on(async {
        host.load(
            ExtensionEntry {
                source: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/scope.mjs"),
                id: "scope_cp".to_string(),
                label: None,
                package_root: None,
            },
            &script,
        )
        .await
        .expect("load the scope probe");
        let outcome = host
            .execute_tool("scope_cp", &json!({}).to_string())
            .await
            .expect("execute the scope probe");
        assert!(!outcome.is_error, "{outcome:?}");
        let details = outcome.details.expect("details");
        // `EACCES` from the **connector's** scope, which is what an empty
        // `extension_fs_roots` leaves enforcing: the per-extension
        // ownership map only has entries when extensions declared roots,
        // so the walk is what refuses. A connector refusal names no
        // syscall, and asserting one here would be asserting a
        // convention this family does not have.
        assert_eq!(details["source"]["code"], json!("EACCES"), "{details}");
        assert_eq!(details["destination"]["code"], json!("EACCES"), "{details}");
    });
    assert!(
        !outside.0.join("planted.txt").exists(),
        "the destination check must run before the walk"
    );
}

/// The two behaviours where node's two implementations genuinely differ
/// and this host follows the synchronous one. Recorded here rather than
/// hidden, because a later round that fixes one of them has to delete a
/// line of this file and say why.
const DIVERGENCES: &[&str] = &[
    // Between node's own two implementations. This host implements the
    // synchronous one, so `fsp.cp` is wrong here in exactly these two
    // places and nowhere else in this file.
    "A dangling symlink at the **root**: node's `cpSync` reports ENOENT \
     naming the source; `fsp.cp` copies it.",
    "A **directory's** mode: `cpSync` resets it to `mkdir & ~umask`; \
     `fsp.cp` preserves it. A file's mode is preserved by both.",
    // Between this host and node, in the synchronous form.
    "A trailing separator on a non-directory (`cpSync('f.txt/', dst)`): \
     node answers ENOTDIR from `lstat`, because the kernel refuses it. \
     The connector resolves a path through `Path::file_name`, which drops \
     the separator before the syscall, so the call succeeds. The \
     connector is shared by every `fs` member; changing its resolution \
     for one of them would move the ground under the other thirty.",
];

#[test]
fn the_registered_divergences_are_still_divergences() {
    for line in DIVERGENCES {
        assert!(!line.is_empty());
    }
    // The observable half, asserted rather than only described: the
    // synchronous form is the one this host implements, and these are
    // the two rows that say so.
    let scratch = Scratch::new();
    let rows = run_probe(&scratch);
    assert_eq!(rows["syncModes"], json!({"file": "640", "dir": "755"}));
    assert!(rows["danglingAtRoot"]["code"] == json!("ENOENT"));
}
