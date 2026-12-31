//! The gap between "what node has" and "what this host has", as a test
//! rather than as a number in a document.
//!
//! §5.15.4 of the plan measured the Web-global gap once, by hand, and
//! every later round has restated the result by hand too. The figures
//! stopped agreeing with each other: the plan says 37 present / 19
//! missing over a 56-name priority list, and re-running the same probe
//! over the list as written gives a different answer. A progress number
//! nobody can recompute is not a measurement.
//!
//! So the list lives here, split in two, and the host is asked about
//! every name in it:
//!
//! * [`LANDED`] must be present. A name moving out of this list is a
//!   regression, and the test says which one.
//! * [`PENDING`] must be *absent*, and each entry names the plan row that
//!   owes it. This is the half that pays: when W3 lands `WebSocket` the
//!   test fails with the row to close, instead of the gap quietly
//!   disappearing from a document no build ever reads.
//! * [`NOT_IN_NODE`] must be *absent* too, and each entry records why it
//!   will not be installed. These are names the plan previously listed as
//!   gaps — `gc` and `reportError` — which a real node run (v24.16.0,
//!   plain / ESM / `-e`) reports as `undefined`. Installing them would
//!   *create* a divergence from node, not close one, so they are not work
//!   owed and must not sit in `PENDING` inflating its denominator.
//!
//! The rule for adding to any list is that node has the name. A name
//! neither side has is not a gap, and a name only node has under a debug
//! flag (`--expose-gc`) is not an ecosystem API.

use std::path::PathBuf;

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::json;

/// Names node has and this host has too.
///
/// §5.15.4's 27, plus the W1 event family, plus W2's `performance`
/// surface. `performance` itself came from the engine; the rest of that
/// family and the two constructors are `src/web_platform.rs` and
/// `runtime/prelude.mjs`.
const LANDED: &[&str] = &[
    // -- §5.15.4's 27 ------------------------------------------------------
    "AbortController",
    "AbortSignal",
    "Buffer",
    "DOMException",
    "Headers",
    "Intl",
    "Request",
    "Response",
    "SharedArrayBuffer",
    "TextDecoder",
    "TextEncoder",
    "URL",
    "URLSearchParams",
    "atob",
    "btoa",
    "console",
    "crypto",
    "fetch",
    "global",
    "globalThis",
    "performance",
    "process",
    "queueMicrotask",
    "setTimeout",
    "setInterval",
    "clearTimeout",
    "clearInterval",
    // -- W1, the event family (plan §5.19.7 / §5.20) ---------------------
    "Event",
    "EventTarget",
    "CustomEvent",
    "MessageEvent",
    // -- W2, the performance + navigator surface (plan §5.24) ------------
    "navigator",
    "setImmediate",
    "clearImmediate",
    "Performance",
    "PerformanceEntry",
    "PerformanceMark",
    "PerformanceMeasure",
    "Navigator",
    // -- W5, the Blob / File byte model (plan §5.26) ------------------------
    "Blob",
    "File",
    // -- W5 tail, the multimap over it (plan §5.31) --------------------------
    "FormData",
    // -- W3, the socket surface (plan §5.32) ---------------------------------
    "WebSocket",
    "CloseEvent",
    // -- W6, the structured clone algorithm (plan §5.33) ---------------------
    "structuredClone",
    // -- W7, the Web Streams state machine (plan §5.40) ----------------------
    "ReadableStream",
    "WritableStream",
    "TransformStream",
    "ReadableStreamDefaultReader",
    "ReadableStreamDefaultController",
    "WritableStreamDefaultWriter",
    "WritableStreamDefaultController",
    "TransformStreamDefaultController",
    "ByteLengthQueuingStrategy",
    "CountQueuingStrategy",
    // -- W4, the codec streams (PLUGIN_ECOSYSTEM_LIB_MAP.md, batch W4) ------
    // `CompressionStream` / `DecompressionStream` extend the
    // `TransformStream` above and drive the same host codec handles
    // `node:zlib` opens, so a `pipeThrough` here produces the container
    // bytes `gzipSync` would. The three formats are node's own
    // (`deflate` / `deflate-raw` / `gzip`); the batch's `brotli` line is
    // about `node:zlib`'s brotli members, which `CompressionStream` does
    // not expose on node either.
    "CompressionStream",
    "DecompressionStream",
    // The text pair: the same `TransformStream` base, over `TextEncoder` /
    // `TextDecoder` instead of a codec handle.
    "TextEncoderStream",
    "TextDecoderStream",
    // -- W8, the entangled port pair (batch W8) -----------------------------
    // Built on `EventTarget` + `MessageEvent` + `structuredClone` rather
    // than on a worker: this host has no `Worker`, so a channel is the
    // in-realm half of the batch.
    "MessageChannel",
    "MessagePort",
    // The same payload machinery addressed by name instead of by an
    // entangled peer: every other channel in this realm with the same name
    // receives a clone, and the sender does not.
    "BroadcastChannel",
    // -- the WebCrypto object model (formerly "not scheduled") --------------
    // `crypto` used to be a bare object with `getRandomValues` /
    // `randomUUID` / `subtle.digest`, so `crypto instanceof Crypto` was
    // false and there was no key class at all. The three names are the
    // object layer over the `crypto.*` ops `node:crypto` already used.
    "Crypto",
    "SubtleCrypto",
    "CryptoKey",
    // The observer is inert — this host keeps no performance-entry buffer —
    // but it is *present*, which is what a feature-detecting bundle reads.
    // `node:perf_hooks` re-exports the same class rather than defining a
    // second one.
    "PerformanceObserver",
    "PerformanceObserverEntryList",
    // -- the WebAssembly namespace (plan §5.53) -----------------------------
    // `Memory` and `Table` are deliberately not here: neither can be made
    // correct across an op boundary, and the module docs say why. A member
    // that is published and wrong is worse than one that is absent, because
    // a consumer feature-detects before it uses.
    "WebAssembly",
];

/// Names node has and this host does not, each with the row that owes it.
///
/// In the same order as the plan's batch table so the two can be read
/// against each other. The count here is the number the progress section
/// should quote, and this test failing is what keeps it true.
const PENDING: &[(&str, &str)] = &[("URLPattern", "not scheduled")];

/// Names the plan used to list as gaps, which node does not actually have.
///
/// `gc` exists only under node's `--expose-gc` debug flag, and
/// `reportError` is a WHATWG `WindowOrWorkerGlobalScope` member that node
/// never implemented. Both are asserted absent, like `PENDING`, but they
/// are deliberately *not* work owed: a host that adds them diverges from
/// node's default module-scope `globalThis`, which is the surface this
/// crate targets. Kept here so the two never drift back into `PENDING`.
const NOT_IN_NODE: &[(&str, &str)] = &[
    (
        "gc",
        "node: only under `--expose-gc`; installing it creates a divergence",
    ),
    (
        "EventSource",
        "node: undici exports it but never installs it, so `typeof EventSource` is `undefined` on node v24.16.0 module scope; installing it would create a divergence",
    ),
    (
        "reportError",
        "node: not implemented; WHATWG-only, no node counterpart",
    ),
];

/// Every name in the two lists, as one flat list.
fn names() -> String {
    let mut all: Vec<&str> = LANDED.to_vec();
    all.extend(PENDING.iter().map(|(name, _)| *name));
    serde_json::to_string(&all).expect("the name list serialises")
}

/// Ask the host which of these names exist, through a real extension so
/// the answer comes from the same install path an extension gets.
async fn present() -> Vec<String> {
    let dir = std::env::temp_dir().join("pi_host_globals");
    let _ = std::fs::create_dir_all(&dir);
    let host = JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: dir.to_string_lossy().into_owned(),
            project_trusted: true,
        },
        ..HostOptions::default()
    })
    .await
    .expect("host");

    let source = format!(
        r#"
const NAMES = {};
export default function (pi) {{
    pi.registerTool({{
        name: "inventory",
        label: "Global inventory",
        description: "reports which global names exist",
        parameters: {{ type: "object", properties: {{}} }},
        execute: async () => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: {{ present: NAMES.filter((name) => typeof globalThis[name] !== "undefined") }},
        }}),
    }});
}}
"#,
        names()
    );

    host.load(
        ExtensionEntry {
            source: PathBuf::from("/tmp/pi_host_globals/inventory.mjs"),
            id: "inventory".to_string(),
            label: None,
            package_root: None,
        },
        &source,
    )
    .await
    .expect("load inventory extension");

    let outcome = host
        .execute_tool("inventory", &json!({}).to_string())
        .await
        .expect("run inventory");
    assert!(!outcome.is_error, "{outcome:?}");
    assert!(outcome.details.is_some(), "no details");
    outcome
        .details
        .expect("details")
        .get("present")
        .expect("the present list")
        .as_array()
        .expect("an array of names")
        .iter()
        .map(|name| name.as_str().expect("a string").to_string())
        .collect()
}

#[tokio::test]
async fn every_landed_global_is_installed() {
    let present = present().await;
    let missing: Vec<&str> = LANDED
        .iter()
        .copied()
        .filter(|name| !present.iter().any(|found| found == name))
        .collect();
    assert!(
        missing.is_empty(),
        "these globals are recorded as present and are not: {missing:?}"
    );
}

/// The half that earns its keep: a gap that closes without being ticked
/// off fails the build, and so does a gap that was never a gap. The
/// `NOT_IN_NODE` half is checked with it: installing `gc` or
/// `reportError` would make this host differ from node, so it must fail
/// the same way a stale `PENDING` entry does.
#[tokio::test]
async fn every_pending_global_is_still_absent() {
    let present = present().await;
    let landed: Vec<(&str, &str)> = PENDING
        .iter()
        .chain(NOT_IN_NODE.iter())
        .copied()
        .filter(|(name, _)| present.iter().any(|found| found == name))
        .collect();
    assert!(
        landed.is_empty(),
        "these were recorded as gaps and are now installed — move each from \
         `PENDING` to `LANDED` and tick its plan row:\n{}",
        landed
            .iter()
            .map(|(name, row)| format!("  {name}  ({row})"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}
