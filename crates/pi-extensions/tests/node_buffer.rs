//! `node:buffer` differential against real Node.
//!
//! The eighth `node:*` module to move out of `runtime/prelude.mjs` into
//! Rust, and the one where the previous implementation was wrong rather
//! than merely absent. Almost nothing in `src/runtime/builtins/buffer.rs`
//! is arithmetic: the codecs are the Rust op table's, the byte orders are
//! `DataView`'s, the search is a slice comparison, and what is left is
//! Node's argument contract — which of two invalid arguments is named,
//! what the rejection says, and in which order the two are looked at.
//!
//! `fixtures/buffer_probe.mjs` runs verbatim here and under `node`
//! v24.16.0, which recorded `fixtures/buffer_node.json` — 2,243 leaves
//! over twelve groups plus the published shape. The recording is the
//! argument for every rule in the install script: the four-argument shift
//! `write` and `fill` perform, an interval written `>= 0 && <=
//! 9007199254740991` while the received value is separated, and the range
//! a backwards search walks are all only findable by asking Node.
//!
//! # What the probe found
//!
//! It was written first and the module written to it, so the diff list is
//! also the list of bugs no other test could see:
//!
//! * `subarray` did not share its parent's `ArrayBuffer`. The engine's
//!   species constructor asks `BufferBase` for
//!   `new BufferBase(sharedArrayBuffer, 0, 1)`, whose `super(view)`
//!   **copies**; the view looked right — same prototype, plausible
//!   offset — and was detached.
//! * `write` and `fill` had no argument shift at all, so `buf.write("hi")`,
//!   `buf.utf8Write("hi")` and `buf.fill("61", "hex")` threw where Node
//!   answers.
//! * `Buffer.byteLength("abc", "nope")` threw; Node measures it as utf8,
//!   and answers `0` for the empty string before it looks at the encoding.
//! * `lastIndexOf` searched only the positions adjacent to `from`, so
//!   `Buffer.from("hello").lastIndexOf("l", 4)` was `-1` where Node
//!   answers `3`.
//! * `readUIntLE` and its seven siblings were merged into the fixed-width
//!   aliases, which left eight names off the prototype and made
//!   `readUIntLE(0, 6)` impossible to call.
//! * `equals` named its argument `buf2`, the shared compare helper's name,
//!   where Node names it `otherBuffer`.
//!
//! # The accepted divergences
//!
//! [`accepted_divergence`] names seven rules, and all seven are deliberate
//! rather than unfinished:
//!
//! * `/arg/alloc-max-plus-one` — `Buffer.alloc(2 ** 32)` is a four-gigabyte
//!   buffer in Node. This host allocates through QuickJS's `Uint8Array`,
//!   which refuses the size, so the call answers `RangeError "invalid
//!   array buffer length"` instead. Serving it would mean a lazily-backed
//!   buffer or a hard 4 GiB reservation, and nothing in the corpus asks.
//! * `/arg/proto-length` — `String(Buffer.prototype.length)` throws in
//!   both engines because the `%TypedArray%` getter will not take a plain
//!   object, and the *prose* differs: V8 names the getter,
//!   "Method get TypedArray.prototype.length called on incompatible
//!   receiver [object Object]", and QuickJS says "not a TypedArray". The
//!   throw, the constructor and the `TypeError` are the same.
//! * `/arg/read-bigint-on-uint`, `/arg/read-uint-on-bigint` — the error
//!   for `buf.readUInt16BE(0) + 1n` comes from the engine's `+`, not from
//!   this module: V8 says "Cannot mix BigInt and other types, use explicit
//!   conversions" and QuickJS says "cannot convert BigInt to number".
//! * `/build/allocUnsafe3` — `allocUnsafe` is a view onto uninitialized
//!   memory in Node and a zero-filled `Uint8Array` here. A caller that
//!   reads before it writes gets zeros, which is the less surprising of the
//!   two, and reproducing Node would need unsafe code this crate forbids.
//! * `/bytes/isAscii`, `/bytes/isUtf8` — `isAscii` and `isUtf8` are on
//!   Node's *module*, not on the class, so `Buffer.isAscii(..)` throws in
//!   both hosts and only the engine's prose differs.
//! * `/shape/default_is_module`, `/shape/module_keys` — the host-wide
//!   convention: every Rust-owned module publishes `default` as the module
//!   object itself, where Node's `default` is `module.exports` and the
//!   namespace wraps it. `node_path.rs` and `node_url.rs` assert the same
//!   thing.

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
            "pi_node_buffer/{}-{name}-{unique}",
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
        name: "buffer_diff",
        label: "node:buffer differential",
        description: "runs the node:buffer differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: __pi_buffer_differential(),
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
            source: PathBuf::from(format!("/tmp/pi_node_buffer/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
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

/// The paths this host does not match Node on, each with a cause, rather
/// than a list of the leaves that differ today. A rule that stops
/// describing reality fails the assertion below, so the list cannot quietly
/// grow — nor sit still while the host catches up underneath it.
fn accepted_divergence(path: &str) -> Option<&'static str> {
    // 1. A four-gigabyte allocation. `validateNumber` passes it in both
    //    hosts; only Node's allocator can serve it.
    if path.starts_with("/arg/alloc-max-plus-one/") {
        return Some("a four-gigabyte allocation is refused, not served");
    }
    // 3. The `%TypedArray%.prototype.length` getter on a plain object.
    if path == "/arg/proto-length/message" {
        return Some("engine prose: V8 names the getter, QuickJS does not");
    }
    // 4. `+` with a Number and a BigInt, which the engine rejects before
    //    this module is involved.
    if path == "/arg/read-bigint-on-uint/message" || path == "/arg/read-uint-on-bigint/message" {
        return Some("engine prose: BigInt mixed into `+`");
    }
    // 5. Uninitialized memory. `allocUnsafe` cannot be *unsafe* here:
    //    `pi-extensions` is `#![forbid(unsafe_code)]`.
    if path == "/build/allocUnsafe3/value" {
        return Some("`allocUnsafe` is zero-filled here, uninitialized in Node");
    }
    // 6. `isAscii`/`isUtf8` live on the module in Node, so calling them on
    //    the class throws in both hosts and only the prose differs.
    if path == "/bytes/isAscii/message"
        || path == "/bytes/isUtf8/message"
        || path == "/bytes/isUtf8Bad/message"
    {
        return Some("engine prose: `isAscii`/`isUtf8` are on the module, not the class");
    }
    // 7 and 8. `default` on the module object: the host-wide convention
    //    every Rust-owned module follows, and the one extra key it adds to
    //    `Object.keys`.
    if path == "/shape/default_is_module" {
        return Some("`default === mod`, the host-wide convention");
    }
    if path == "/shape/module_keys" {
        return Some("`default` is an own key, which Node's module object lacks");
    }
    None
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/buffer_node.json")).expect("baseline parses")
}

#[test]
fn node_buffer_matches_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/buffer_probe.mjs"));
    let got = rt().block_on(probe("buffer_diff", &source));

    let mut all = Vec::new();
    collect_differences(&expected, &got, "", &mut all);
    let mut differences = Vec::new();
    let mut accepted: Vec<(String, &'static str)> = Vec::new();
    for (path, want, value) in all {
        match accepted_divergence(&path) {
            Some(reason) => accepted.push((path, reason)),
            None => differences.push((path, want, value)),
        }
    }

    // Every rule above has to still describe a real divergence. A rule that
    // matches nothing is a rule nobody needs, and a fixture that stopped
    // producing the rows it was written for would pass while testing
    // nothing.
    for (rule, path) in [
        (
            "a four-gigabyte allocation is refused, not served",
            "/arg/alloc-max-plus-one/value",
        ),
        (
            "engine prose: V8 names the getter, QuickJS does not",
            "/arg/proto-length/message",
        ),
        (
            "engine prose: BigInt mixed into `+`",
            "/arg/read-uint-on-bigint/message",
        ),
        (
            "`allocUnsafe` is zero-filled here, uninitialized in Node",
            "/build/allocUnsafe3/value",
        ),
        (
            "engine prose: `isAscii`/`isUtf8` are on the module, not the class",
            "/bytes/isUtf8/message",
        ),
        (
            "`default === mod`, the host-wide convention",
            "/shape/default_is_module",
        ),
        (
            "`default` is an own key, which Node's module object lacks",
            "/shape/module_keys",
        ),
    ] {
        assert!(
            accepted
                .iter()
                .any(|(seen, reason)| *reason == rule && seen == path),
            "the accepted divergence `{rule}` no longer covers `{path}`: either Node \
             changed or this host caught up, and the rule should be revisited"
        );
    }

    assert!(
        differences.is_empty(),
        "node:buffer diverges from Node at {} path(s):\n{}",
        differences.len(),
        differences
            .iter()
            .map(|(path, want, got)| format!("  {path}\n    node: {want}\n    host: {got}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}
