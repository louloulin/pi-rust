//! The `WebAssembly` namespace — the differential gate for the corpus's
//! largest missing web global.
//!
//! `scripts/extension_ecosystem_coverage.py` measures the installed corpus
//! (15,107 source files) and reports `WebAssembly` as the single largest
//! uncovered web global at **172 references**, the next being
//! `MessageChannel` at 48. Two production packages need it:
//! `@shikijs/engine-oniguruma` (syntax highlighting) and `web-tree-sitter`
//! (parsing).
//!
//! # Why a fixture
//!
//! The observable surface is node's *implementation*, not the WebAssembly
//! spec, and six places where the two disagree were all found by recording
//! node rather than by reading the spec:
//!
//! * `WebAssembly.Module.prototype` has **no** `byteLength`.
//! * `Module`'s prototype chain is `Module → AbstractModuleSource → Object`.
//! * `Module` and the three error classes are not `Function.prototype`-
//!   based; `Instance` and the free functions are.
//! * `WebAssembly.Function` does not exist — the JS-BigInt integration is
//!   a proposal — so `typeof WebAssembly.Function === "undefined"` is the
//!   correct answer, and `web-tree-sitter` gates a typed-function path on
//!   exactly that check.
//! * A missing import *module* is a `TypeError`; a missing or wrong-typed
//!   import *member* is a `LinkError`.
//! * An exported function's `name` is its export **index**, and its
//!   `toString()` is `function 0() { [native code] }` — Emscripten's
//!   `getCFunc` machinery pattern-matches that string.
//!
//! `fixtures/webassembly_probe.mjs` records all of it on node v24.16.0; this
//! test replays the same probe inside the host and diffs leaf by leaf, so a
//! divergence names the exact path.
//!
//! # The accepted differences are load-bearing, not cosmetic
//!
//! Two families are accepted and each has a recorded cause. `Memory` and
//! `Table` cannot be made correct across an op boundary — `memory.buffer`
//! has to be the same allocation the wasm side reads, and an export table
//! slot has to hand back the *identical* JS callable — so both throw by
//! name rather than shipping something that looks right and is not. The
//! `namespace/ownKeys` difference is the same fact seen from the other
//! side: the keys are absent because the members are, not because the
//! enumeration is broken.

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
            "pi_webassembly/{}-{name}-{unique}",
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

/// The probe plus the tool the test drives it through. The probe is a real
/// ES module, so this exercises the loader rather than a hand-built context.
fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "webassembly_diff",
        label: "WebAssembly differential",
        description: "runs the WebAssembly differential probe",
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
            source: PathBuf::from(format!("/tmp/pi_webassembly/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool("webassembly_diff", &json!({}).to_string())
        .await
        .expect("execute probe");
    assert!(!outcome.is_error, "{outcome:?}");
    outcome.details.expect("details")
}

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
                    Some(other) => {
                        collect_differences(value, other, &format!("{path}/{key}"), out);
                    }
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
            for (index, (x, y)) in a.iter().zip(b).enumerate() {
                collect_differences(x, y, &format!("{path}/{index}"), out);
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
    // `memory.buffer` has to be the same allocation the wasm side reads:
    // Emscripten writes individual bytes through a `Uint8Array` over it and
    // the wasm code reads them later, with no host call in between. In node
    // the `ArrayBuffer` and the linear memory are one allocation; across an
    // op boundary they cannot be, and no amount of copying preserves the
    // invariant. Shipping a `Memory` that answered with a copy would make
    // `new Uint8Array(memory.buffer)[0] = 1` appear to work and then not,
    // which is worse than a member that is simply absent — a consumer
    // feature-detects on `typeof WebAssembly.Memory` and takes its
    // JavaScript-regex fallback, which works. Owed by
    // `docs/PLAN_PI_EXT_RUST_NATIVE.md` §5.52.
    ("/availability/memory", "WebAssembly.Memory is refused: JS and wasm cannot share one linear memory across an op boundary"),
    ("/availability/table", "WebAssembly.Table is refused: a slot's identity cannot be mapped back to a JS callable"),
    // A module whose `(start)` function calls an import. Node resolves the
    // callback during `instantiate`; the host answers `UNRESOLVED_IMPORT_TRAP`
    // instead. `instantiate` is synchronous on the host, so there is no
    // driver loop running to service the callback, and the only alternative
    // would be to park the engine thread on a reply that cannot arrive —
    // which turns a divergence into a hang. A trap is the smaller failure.
    (
        "/importCallbacks/startFunctionCallingAnImport",
        "a (start) function calling an import traps: instantiate is synchronous, so no driver is looping to answer it",
    ),
    // The probe records `null` for an absent member rather than throwing, so
    // the whole subtree is one difference instead of a dozen leaves that all
    // say the same thing.
    ("/memory", "WebAssembly.Memory is not published; see /availability/memory"),
    ("/table", "WebAssembly.Table is not published; see /availability/table"),
    // The same two absences seen through the per-member block. Four leaves
    // each because the probe records `present` / `type` / `length` /
    // `protoIsFunctionPrototype` for every name in the namespace, and an
    // absent member has no value for three of them.
    ("/members/Memory/present", "WebAssembly.Memory is not published; see /availability/memory"),
    ("/members/Memory/type", "WebAssembly.Memory is not published; see /availability/memory"),
    ("/members/Memory/length", "WebAssembly.Memory is not published; see /availability/memory"),
    ("/members/Memory/protoIsFunctionPrototype", "WebAssembly.Memory is not published; see /availability/memory"),
    ("/members/Table/present", "WebAssembly.Table is not published; see /availability/table"),
    ("/members/Table/type", "WebAssembly.Table is not published; see /availability/table"),
    ("/members/Table/length", "WebAssembly.Table is not published; see /availability/table"),
    ("/members/Table/protoIsFunctionPrototype", "WebAssembly.Table is not published; see /availability/table"),
    // The namespace enumerates fewer keys, and the missing ones are exactly
    // the two members above plus the proposal-only `Function` / `Tag` /
    // `Exception` / `JSTag` that node lists but has not shipped. Recorded as
    // a count rather than a list because the list is node's private naming
    // for unimplemented proposals; the fact being asserted is "this host
    // publishes no member it cannot back".
    ("/namespace/ownKeys/length", "node also lists Memory / Table / Function / Tag / Exception / JSTag, which this host does not publish"),
];

fn accepted_divergence(path: &str) -> Option<&'static str> {
    ACCEPTED
        .iter()
        .find(|(accepted, _)| *accepted == path)
        .map(|(_, reason)| *reason)
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/webassembly_node.json")).expect("baseline parses")
}

#[test]
fn webassembly_matches_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/webassembly_probe.mjs"));
    let got = rt().block_on(probe("webassembly_diff", &source));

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
        "WebAssembly diverges from node at {} path(s):\n{}",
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
            "accepted divergence `{path}` no longer describes a real difference ({reason}); \
             drop the row or record what replaced it"
        );
    }
}

/// The corpus's two real consumers both feature-detect before they commit,
/// and both detections have to answer the way node's do or the extension
/// takes a different branch than it was written for.
#[test]
fn corpus_feature_detections_answer_like_node() {
    let source = probe_source(
        r#"
const ADD = "AGFzbQEAAAABBwFgAn9/AX8DAgEABwcBA2FkZAAACgkBBwAgACABags=";

export async function probe() {
  const bytes = new Uint8Array(Buffer.from(ADD, "base64"));
  const module = await WebAssembly.compile(bytes);
  // `instantiate` with a `Module` argument answers a bare `Instance`, not
  // `{ module, instance }`. Getting that wrong is silent — the result is an
  // object whose `.exports` is undefined — and it is the branch
  // `web-tree-sitter` takes when a caller already compiled.
  const instance = await WebAssembly.instantiate(module, {});
  return {
    // `@shikijs/engine-oniguruma` branches on both of these.
    instantiateStreamingIsFunction: typeof WebAssembly.instantiateStreaming === "function",
    // `web-tree-sitter` branches on these.
    moduleInstanceof: module instanceof WebAssembly.Module,
    instanceInstanceof: instance instanceof WebAssembly.Instance,
    functionIsAbsent: typeof WebAssembly.Function,
    addTwoThree: instance.exports.add(2, 3),
  };
}
"#,
    );
    let got = rt().block_on(probe("corpus_detections", &source));
    assert_eq!(got["instantiateStreamingIsFunction"], json!(true));
    assert_eq!(got["moduleInstanceof"], json!(true));
    assert_eq!(got["instanceInstanceof"], json!(true));
    // Absent, not installed: a `Function` that exists would take the
    // typed-function path in `web-tree-sitter` and then fail, because the
    // JS-BigInt integration is not implemented here.
    assert_eq!(got["functionIsAbsent"], json!("undefined"));
    assert_eq!(got["addTwoThree"], json!(5));
}

/// `Memory` and `Table` have to fail *by name*, not silently: a constructor
/// that is missing makes `typeof WebAssembly.Memory === "function"` answer
/// false and the consumer takes its fallback, which is the intended
/// behaviour. A constructor that exists and throws would break a consumer
/// that checks for it before using it.
#[test]
fn absent_members_are_absent_rather_than_throwing() {
    let source = probe_source(
        r#"
export async function probe() {
  return {
    memory: typeof WebAssembly.Memory,
    table: typeof WebAssembly.Table,
    tag: typeof WebAssembly.tag,
    namespaceTag: Object.prototype.toString.call(globalThis.WebAssembly),
  };
}
"#,
    );
    let got = rt().block_on(probe("absent_members", &source));
    assert_eq!(got["memory"], json!("undefined"));
    assert_eq!(got["table"], json!("undefined"));
    assert_eq!(got["tag"], json!("undefined"));
    assert_eq!(got["namespaceTag"], json!("[object WebAssembly]"));
}

// ---------------------------------------------------------------------------
// The import callback bridge
// ---------------------------------------------------------------------------
//
// A wasm function import has to be *called* from inside `Func::call`, on the
// engine thread, while the import function itself lives on the thread that
// owns the JS context — and that thread is the one blocked in the op that
// started the call. rquickjs's `Context::with` is not reentrant, so the naive
// shape deadlocks. These tests drive the loop the prelude actually ships.

/// `(module (import "env" "boom" (func (param i32) (result i32)))
///   (func (export "go") (param i32) (result i32) local.get 0 call 0))`
///
/// Hand-assembled rather than produced by a toolchain so the fixture has no
/// build step: the corpus packages that need this ship prebuilt `.wasm`.
const CALL_THROUGH_IMPORT: &str =
    "AGFzbQEAAAABCwJgAX8Bf2ABfwF/AgwBA2VudgRib29tAAADAgEABwYBAmdvAAEKCAEGACAAEAAL";

#[test]
fn an_import_is_called_with_its_arguments_and_its_answer_is_used() {
    let source = probe_source(&format!(
        r#"
const CALL_THROUGH_IMPORT = "{CALL_THROUGH_IMPORT}";
export async function probe() {{
  const seen = [];
  const module = await WebAssembly.compile(
    Uint8Array.from(Buffer.from(CALL_THROUGH_IMPORT, "base64")),
  );
  const instance = await WebAssembly.instantiate(module, {{
    env: {{
      boom(x) {{
        seen.push(x);
        return x * 3;
      }},
    }},
  }});
  return {{ seen, result: instance.exports.go(7) }};
}}
"#
    ));
    let got = rt().block_on(probe("import_called", &source));
    assert_eq!(got["seen"], json!([7]), "the import saw its argument");
    assert_eq!(got["result"], json!(21), "and its answer was used");
}

/// An import is called **detached**: `this` is `undefined`, not the import
/// module.
///
/// Measured on node v24.16.0, where `this === undefined` inside a wasm
/// import. The natural guess is the opposite — an import object is a plain
/// object and `fn.apply(module, args)` is the obvious way to invoke it — and
/// it is wrong: it makes `this` defined where the engine leaves it
/// undefined, which is observable and which Emscripten's generated imports
/// rely on being absent.
#[test]
fn an_import_is_called_detached() {
    let source = probe_source(&format!(
        r#"
const CALL_THROUGH_IMPORT = "{CALL_THROUGH_IMPORT}";
export async function probe() {{
  const module = await WebAssembly.compile(
    Uint8Array.from(Buffer.from(CALL_THROUGH_IMPORT, "base64")),
  );
  const env = {{
    offset: 100,
    boom(x) {{
      return this === undefined ? x + env.offset : -1;
    }},
  }};
  const instance = await WebAssembly.instantiate(module, {{ env }});
  return {{ result: instance.exports.go(5) }};
}}
"#
    ));
    let got = rt().block_on(probe("import_detached", &source));
    assert_eq!(
        got["result"],
        json!(105),
        "`this` was undefined inside the import"
    );
}

/// A throwing import propagates **its own** error, not a
/// `WebAssembly.RuntimeError`.
///
/// Recorded on node v24.16.0: an `import` that throws `new TypeError("threw
/// 7")` surfaces at the call site as that `TypeError`, with
/// `e instanceof WebAssembly.RuntimeError` answering `false`. A host that
/// wraps it in a `RuntimeError` breaks every consumer that inspects its own
/// error type in the catch — and Emscripten's `abort()` import throws by
/// design, so this is the *normal* path through the bridge, not an edge.
#[test]
fn a_throwing_import_propagates_its_own_error() {
    let source = probe_source(&format!(
        r#"
const CALL_THROUGH_IMPORT = "{CALL_THROUGH_IMPORT}";
export async function probe() {{
  const module = await WebAssembly.compile(
    Uint8Array.from(Buffer.from(CALL_THROUGH_IMPORT, "base64")),
  );
  const instance = await WebAssembly.instantiate(module, {{
    env: {{
      boom(x) {{
        throw new TypeError("threw " + x);
      }},
    }},
  }});
  try {{
    instance.exports.go(7);
    return {{ outcome: "no throw" }};
  }} catch (error) {{
    return {{
      outcome: "threw",
      name: error.name,
      message: error.message,
      isTypeError: error instanceof TypeError,
      isRuntimeError: error instanceof WebAssembly.RuntimeError,
    }};
  }}
}}
"#
    ));
    let got = rt().block_on(probe("import_throw", &source));
    assert_eq!(got["outcome"], json!("threw"));
    assert_eq!(got["name"], json!("TypeError"));
    assert_eq!(got["message"], json!("threw 7"));
    assert_eq!(got["isTypeError"], json!(true));
    assert_eq!(
        got["isRuntimeError"],
        json!(false),
        "node propagates the import's own error, so wrapping it would diverge"
    );
}
