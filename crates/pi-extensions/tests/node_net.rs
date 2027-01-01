//! `node:net` differential against real Node.
//!
//! The fifth `node:*` module to move out of `runtime/prelude.mjs` into
//! Rust (`src/runtime/builtins/net.rs`), and the one where almost
//! nothing of the old implementation survived. Address parsing, ordering
//! and text rendering are `std::net`'s; prefix containment is `ipnet`'s.
//! What is left is the module's own contract, and *that* is what this
//! file checks: which of two invalid arguments Node names, what the
//! rejection says, and what `rules` reads back as.
//!
//! `fixtures/net_probe.mjs` runs verbatim here and under `node`
//! v24.16.0, which recorded `fixtures/net_node.json` — 372 rows over
//! seven groups plus the published shape. The recording is the whole
//! argument: every rule about validation order in the Rust source was
//! measured by handing a method two bad arguments at once and seeing
//! which one it complained about, and the two the prelude got backwards
//! (`addSubnet` parses the network before it looks at the prefix; the
//! address is type-checked before the family) are only findable that way.
//!
//! # What the probe cannot record
//!
//! Node reaches a V8 `CHECK` — `args[1]->IsInt32()` in
//! `SocketAddressBlockListWrap::AddSubnet` — for any `prefix` that is a
//! JavaScript integer but not an int32 Smi, so `addSubnet("1.2.3.0", -0)`,
//! `addSubnet("1.2.3.0", 1e2)` and `addSubnet("1.2.3.0", 1n)` abort the
//! process rather than throwing. There is no baseline for them, and this
//! host answers instead; the divergence is asserted in
//! `an_integer_valued_prefix_that_node_would_crash_on_is_accepted_here`
//! in the module's own unit tests.
//!
//! # The two accepted divergences
//!
//! [`is_accepted_divergence`] names exactly two paths, and both are
//! deliberate rather than unfinished:
//!
//! * `/shape/module` — `Object.keys(net)` lists the same seventeen names
//!   in both, and not in the same **order**. Node's order is the insertion
//!   order of a CommonJS `module.exports` object being built by V8
//!   (`_createServerHandle` first, `isIP` seventh, the four
//!   auto-select-family accessors last), which is an artifact of how
//!   `lib/net.js` happens to be written rather than an API: nothing
//!   iterates `net` for meaning. This host groups the names by what they
//!   are — the classifiers, then the two classes, then the constructors,
//!   then the accessors. Matching V8's construction order would buy byte
//!   equality on `Object.keys` at the cost of a list that reads as an
//!   accident.
//!
//!   This row used to excuse *eleven missing names* — outbound TCP
//!   (`Socket`, `Server`, `createServer`, `SocketAddress`, the
//!   auto-select-family accessors). Plan P6k closed them, over
//!   [`crate::net_tcp`] plus `runtime/net-module.js`, and the set is now
//!   identical; only the order is left.
//! * `/shape/default_is_module` — in Node a CJS namespace has
//!   `default !== net`, because `default` is `module.exports` and `net`
//!   is the ESM wrapper around it. Every Rust-owned module here
//!   publishes `default` as the module object itself, which is what
//!   `node_path.rs` and `node_url.rs` assert; `net` follows the
//!   host-wide convention rather than Node's CJS interop.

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
            "pi_node_net/{}-{name}-{unique}",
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
        name: "net_diff",
        label: "node:net differential",
        description: "runs the node:net differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: __pi_net_differential(),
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
            source: PathBuf::from(format!("/tmp/pi_node_net/{name}.mjs")),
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

/// The two paths this host is allowed to answer differently. See the
/// module docs; each is a recorded decision, not a gap.
fn is_accepted_divergence(path: &str) -> bool {
    matches!(path, "/shape/module" | "/shape/default_is_module")
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/net_node.json"))
        .expect("the recorded Node baseline parses")
}

#[test]
fn node_net_matches_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/net_probe.mjs"));
    let got = rt().block_on(probe("net_diff", &source));

    let mut all = Vec::new();
    collect_differences(&expected, &got, "", &mut all);
    // The accepted divergences are a fixed, documented list rather than
    // a growing one: if one of them stops being a divergence, that is a
    // failure too, because the reason it was recorded no longer holds.
    let (accepted, differences): (Vec<_>, Vec<_>) = all
        .into_iter()
        .partition(|(path, _, _)| is_accepted_divergence(path));
    let mut accepted_paths = accepted
        .iter()
        .map(|(path, ..)| path.as_str())
        .collect::<Vec<_>>();
    accepted_paths.sort_unstable();
    assert_eq!(
        accepted_paths,
        vec!["/shape/default_is_module", "/shape/module"],
        "the accepted divergences changed; re-measure Node and either narrow \
         `is_accepted_divergence` or fix the module"
    );
    assert!(
        differences.is_empty(),
        "node:net diverges from Node at {} path(s):\n{}",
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
    // A differential against a fixture that recorded nothing would pass
    // for any implementation, including a stub. These are the row counts
    // the probe is supposed to produce, so a fixture that silently stops
    // covering a group fails here rather than passing quietly.
    let baseline = recorded();
    for (group, count) in [
        ("is_ip", 64),
        ("coercion", 15),
        ("add", 43),
        ("check", 107),
        ("order", 50),
        ("mapped", 23),
        ("text", 65),
    ] {
        let rows = baseline
            .get(group)
            .unwrap_or_else(|| panic!("the baseline has no `{group}` group"))
            .as_array()
            .unwrap_or_else(|| panic!("`{group}` is not an array"));
        assert_eq!(rows.len(), count, "`{group}` lost rows");
    }
    // The shape group is the one the two accepted divergences live in,
    // so it has to be there for them to mean anything.
    for key in [
        "rules",
        "toJSON",
        "fromJSON",
        "own_keys",
        "prototype",
        "module",
        "default_is_module",
        "createConnection",
        "connect",
    ] {
        assert!(
            baseline["shape"].get(key).is_some(),
            "the baseline shape has no `{key}`"
        );
    }
}

#[test]
fn the_validation_order_is_pinned_and_not_the_obvious_one() {
    // Two of these are the orders the prelude had backwards, and both
    // only show up when a caller passes two bad arguments at once. They
    // are asserted apart from the differential because they are the
    // module's most fragile contract: a future edit that reorders two
    // lines in `add` breaks them, and the reason is worth more than the
    // fixture line.
    let baseline = recorded();
    let order = baseline["order"].as_array().expect("the order group");
    let row = |label: &str| -> Value {
        order
            .iter()
            .find(|entry| entry[0] == json!(label))
            .unwrap_or_else(|| panic!("the order group has no `{label}` row"))[1]
            .clone()
    };

    // The network is parsed before the prefix is even looked at, so a
    // malformed network with a string prefix is an address failure.
    assert_eq!(
        row("S netParse+prefixType")["code"],
        json!("ERR_INVALID_ADDRESS")
    );
    // And the address is type-checked before the family is validated, so
    // `addAddress(1234, "ipv5")` blames the address rather than the family.
    assert_eq!(
        row("A addrType+familyValue")["code"],
        json!("ERR_INVALID_ARG_TYPE")
    );
    assert!(
        row("A addrType+familyValue")["message"]
            .as_str()
            .expect("a message")
            .starts_with("The \"address\" argument"),
        "the address is named, not the family"
    );
    // `addRange` parses `start` before it type-checks `end`.
    assert_eq!(
        row("R startParse+endType")["code"],
        json!("ERR_INVALID_ADDRESS")
    );
}

#[test]
fn a_rule_list_is_usable_without_knowing_it_is_a_rule_list() {
    rt().block_on(a_rule_list_is_usable_without_knowing_it_is_a_rule_list_inner());
}

async fn a_rule_list_is_usable_without_knowing_it_is_a_rule_list_inner() {
    // The corpus consumer: `https-proxy-agent` builds a `BlockList` from
    // `NO_PROXY` and asks it about a hostname's address on every proxy
    // decision. This is that path end to end, through the published
    // module, and it is the reason the `rules` / `toJSON` / `fromJSON`
    // trio exists at all — a `BlockList` that cannot be serialised
    // cannot be cached.
    let scratch = Scratch::new("net_proxy");
    let source = r#"
        import net from "node:net";
        export default function (pi) {
            pi.registerTool({
                name: "net_proxy",
                label: "node:net proxy path",
                description: "exercises the NO_PROXY shape",
                parameters: { type: "object", properties: {} },
                execute: () => {
                    const list = new net.BlockList();
                    list.addSubnet("10.0.0.0", 8);
                    list.addAddress("127.0.0.1");
                    list.addRange("192.168.1.10", "192.168.1.20");
                    // A cache would round-trip the list through its own
                    // text form; that is the whole point of `toJSON`.
                    const restored = new net.BlockList();
                    restored.fromJSON(JSON.stringify(list.toJSON()));
                    return {
                        content: [{ type: "text", text: "ok" }],
                        details: {
                            direct: [
                                list.check("10.1.2.3"),
                                list.check("127.0.0.1"),
                                list.check("192.168.1.15"),
                                list.check("8.8.8.8"),
                            ],
                            restored: [
                                restored.check("10.1.2.3"),
                                restored.check("127.0.0.1"),
                                restored.check("192.168.1.15"),
                                restored.check("8.8.8.8"),
                            ],
                            text: list.toJSON(),
                        },
                    };
                },
            });
        }
    "#;
    let host = host_in(&scratch.as_str()).await;
    host.load(
        ExtensionEntry {
            source: PathBuf::from("/tmp/pi_node_net/net_proxy.mjs"),
            id: "net_proxy".to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load the proxy probe");
    let outcome = host
        .execute_tool("net_proxy", &json!({}).to_string())
        .await
        .expect("execute the proxy probe");
    let details = outcome.details.expect("details");

    assert_eq!(details["direct"], json!([true, true, true, false]));
    assert_eq!(
        details["restored"], details["direct"],
        "a `toJSON` / `fromJSON` round trip has to answer the same questions"
    );
    assert_eq!(
        details["text"],
        json!([
            "Range: IPv4 192.168.1.10-192.168.1.20",
            "Address: IPv4 127.0.0.1",
            "Subnet: IPv4 10.0.0.0/8",
        ])
    );
}
