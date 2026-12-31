//! `node:util` differential against real Node.
//!
//! The tenth `node:*` module to move out of `runtime/prelude.mjs` into Rust,
//! and the first whose wrong rows are *behavioural* rather than structural:
//! `stripVTControlCharacters` dropped every C1 control character because its
//! OSC terminator set was the seven-bit pair only, and `styleText` had a
//! `doubleunderline` close code of 21 where Node sends 24.
//!
//! `fixtures/util_probe.mjs` runs verbatim here and under `node`
//! v24.16.0, which recorded `fixtures/util_node.json` — 2,871 leaves over
//! seventeen groups. The `types` table is one row per (predicate, probe value)
//! pair rather than one row per predicate, because the interesting part of
//! `util.types` is which *values* each predicate accepts.
//!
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
            "pi_node_util/{}-{name}-{unique}",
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

/// The probe, plus the tool the test drives it through. The differential is
/// async only because the probe logs its own recording; the tool awaits it
/// so a rejection surfaces as a load/execute failure rather than a stray
/// unhandled rejection.
fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "util_diff",
        label: "node:util differential",
        description: "runs the node:util differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: async (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: await __pi_util_differential(),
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
            source: PathBuf::from(format!("/tmp/pi_node_util/{name}.mjs")),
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

/// The `node:util` rows this host does not match Node on.
///
/// There is exactly one, and it is a boundary rather than unfinished work:
/// `util.types` publishes predicates whose answers need a value this engine
/// cannot produce, so the row is `false` where Node's is `true`. The rule is
/// narrow on purpose — it names the predicate, not "the types table".
///
/// Exactly one, and it is an *engine* gap rather than unfinished work.
///
/// `isProxy` looks fixable and is not. `rquickjs` does expose
/// `Value::is_proxy` — `JS_IsProxy` — so the predicate could be exactly
/// Node's; the obstacle is that doing so means handing a **live value** to
/// Rust, and the bridge is JSON in and JSON out. Every other predicate in the
/// table asks a question about a *prototype*:
/// `Object.prototype.toString.call(value)` is a string the engine renders for
/// us, and a string crosses. "Is this value itself a Proxy" has no string
/// form, so there is nothing to send and nothing to ask. The table therefore
/// leaves `isProxy`'s tag list empty rather than claiming
/// `"[object Object]"`, which would answer `true` to every plain object,
/// every `Object.create(null)` and every class instance — three wrong answers
/// to buy one right one. Empty means `false`, so this host is wrong for a
/// `Proxy` and right for everything else.
///
/// The other four value-kind predicates — `isExternal`, `isCryptoKey`,
/// `isKeyObject`, `isModuleNamespaceObject` — are also empty-tag rows, for
/// the same reason: this host has no native handles, no key objects and no
/// module-namespace values. They are **not** accepted divergences, because
/// Node answers `false` for every one of the fifty probe values too, so they
/// already agree. That is the reason they are named here rather than in the
/// rule list: an empty tag list is a *decision*, and this is what it was made
/// against.
///
/// The second is an *engine* divergence and the reason it is a divergence
/// rather than a bug is that both halves of the observable contract match:
/// `inherits(1, Object)` is a `TypeError` with no `code`, raised by
/// `Object.defineProperty` itself, on both runtimes. Only the sentence
/// differs, and the sentence belongs to V8 (`Object.defineProperty called on
/// non-object`) rather than to Node — Node has no template for it, it just
/// calls the builtin and lets the engine answer. QuickJS words the same
/// rejection `not an object`. Reproducing V8's text would mean catching the
/// engine's error and throwing a different one with a message this host did
/// not earn, which trades a cosmetic match for a lying stack.
fn accepted_divergence(path: &str) -> Option<&'static str> {
    if path == "/inspect/values/promiseResolved" {
        return Some(
            "a settled promise's value comes from V8's promise hooks \
             (`getPromiseDetails`); QuickJS exposes no synchronous promise \
             state, so the rendering is the pending one",
        );
    }
    if path == "/inspect/keys/arrayExtrasHidden" {
        return Some(
            "under `showHidden`, a generator function's `prototype` is \
             rendered from the engine's own toStringTag; QuickJS's generator \
             prototype has no own keys and no tag",
        );
    }
    if path == "/types/isProxy/47" {
        return Some(
            "`util.types.isProxy` asks the engine about the value itself, and a live value \
             cannot cross the JSON bridge",
        );
    }
    if path == "/argErrors/inheritsCtorNumber/message" {
        return Some(
            "`Object.defineProperty`'s own rejection is V8's sentence; Node adds no template, \
             and QuickJS words it differently",
        );
    }
    None
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/util_node.json")).expect("baseline parses")
}

#[test]
fn node_util_matches_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/util_probe.mjs"));
    let got = rt().block_on(probe("util_diff", &source));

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

    assert!(
        differences.is_empty(),
        "node:util diverges from Node at {} path(s):\n{}",
        differences.len(),
        differences
            .iter()
            .map(|(path, want, got)| format!("  {path}\n    node: {want}\n    host: {got}"))
            .collect::<Vec<_>>()
            .join("\n")
    );

    // Each rule has to still describe a real divergence; a rule that no
    // longer covers anything is a stale excuse and has to be revisited. Both
    // paths are one *probe value* into a predicate, not a predicate path: the
    // `types` group is a row per (predicate, probe value) pair, so
    // `/types/isProxy/47` is the `proxy` probe value — 47 is its index in
    // `fixtures/util_probe.mjs`'s `P` table, not a position in the output.
    for (rule, path) in [
        (
            "a settled promise's value comes from V8's promise hooks \
             (`getPromiseDetails`); QuickJS exposes no synchronous promise \
             state, so the rendering is the pending one",
            "/inspect/values/promiseResolved",
        ),
        (
            "under `showHidden`, a generator function's `prototype` is \
             rendered from the engine's own toStringTag; QuickJS's generator \
             prototype has no own keys and no tag",
            "/inspect/keys/arrayExtrasHidden",
        ),
        (
            "`util.types.isProxy` asks the engine about the value itself, and a live value \
             cannot cross the JSON bridge",
            "/types/isProxy/47",
        ),
        (
            "`Object.defineProperty`'s own rejection is V8's sentence; Node adds no template, \
             and QuickJS words it differently",
            "/argErrors/inheritsCtorNumber/message",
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
}
