//! `node:net`'s socket half, differentially against real Node.
//!
//! The companion to [`node_net`], which covers the same module's *value*
//! half: address classification and `BlockList`. This file covers the half
//! that is not a value — `Socket`, `Server`, `SocketAddress` and the
//! auto-select-family accessors — and it is the first differential in this
//! directory that opens a real connection.
//!
//! # Why a differential is even possible for a socket
//!
//! A socket has an OS-assigned port, a local address the OS picks, and a
//! byte count that depends on how the kernel segmented the stream. None of
//! those can be compared literally, so the probe never records them
//! literally: it binds port `0` and reads the port back, it reduces an
//! address to `{is_loopback, family, port_is_number}`, and it asserts
//! `is_buffer` rather than a payload. What is left to compare is the part
//! that *is* a contract — the argument validation order, the state
//! transitions, the event order, the error text — and that is exactly the
//! part a reimplementation gets wrong.
//!
//! # The host
//!
//! [`crate::net_tcp`] owns the socket: a thread per connection, a
//! `std::net::TcpStream`, `getaddrinfo` for the name, and `socket2` for
//! the two socket options `std` does not have. `runtime/net-module.js`
//! owns the class, and `Socket` is a `node:stream` `Duplex` subclass rather
//! than a re-implementation of one, so `pipe()`, `for await`, `read()` and
//! the backpressure accounting are inherited rather than rebuilt. The
//! events reach JavaScript as a direct callback from a runtime task; see
//! §5.46.1 of `docs/PLAN_PI_EXT_RUST_NATIVE.md` for why that shape was
//! chosen over the `WebSocket` global's poll-per-event pump.
//!
//! # What the probe cannot record
//!
//! Nothing here needs a network: every connection is to `127.0.0.1` on a
//! port this same run just bound, and the one refusal is to port `1` on
//! loopback. A differential that needed the internet would be one nobody
//! runs, which is the same argument the other probes in this directory
//! make about their inputs.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use pi_extensions::policy_snapshot::{Capability, ExtensionPolicy, PolicyMode, PolicySnapshot};
use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::{json, Value};

/// `node:net` binds a port and dials one, which is the same
/// network side effect `fetch` and `host_http_listen` are — so all five
/// host imports answer to [`Capability::Http`], and the gate is the same
/// axis. A test that did not permit it would be testing a refusal.
fn permitting() -> PolicySnapshot {
    PolicySnapshot::compile(
        &ExtensionPolicy::new(PolicyMode::Permissive),
        &HashMap::new(),
    )
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

async fn host_with(policy: PolicySnapshot) -> JsExtensionHost {
    JsExtensionHost::with_options(
        HostOptions {
            // Nine groups, most of them a real connection on loopback. The
            // default 5s per-tool budget is not a socket's budget: it is
            // sized for a tool that computes, and this one waits on the
            // kernel. A hang here should show up as a failing differential,
            // not as a timeout that hides the result.
            timeout: Some(std::time::Duration::from_secs(120)),
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: std::env::temp_dir().to_string_lossy().into_owned(),
                project_trusted: true,
            },
            ..HostOptions::default()
        }
        .with_policy(Arc::new(policy)),
    )
    .await
    .expect("host")
}

/// The probe, plus the tool that drives it.
///
/// `execute` is `async` because most of the groups are: a differential that
/// could not await a `connect` would be a differential of the validation
/// rules only, and those are the easy half.
fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "net_tcp_diff",
        label: "node:net socket differential",
        description: "runs the node:net socket differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: async () => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: await __pi_net_tcp_differential(),
        }}),
    }});
}}
"#
    )
}

async fn run(policy: PolicySnapshot) -> Value {
    let source = probe_source(include_str!("fixtures/net_tcp_probe.mjs"));
    let host = host_with(policy).await;
    host.load(
        ExtensionEntry {
            source: PathBuf::from("/tmp/pi_net_tcp/net_tcp_diff.mjs"),
            id: "net_tcp_diff".to_string(),
            label: None,
            package_root: None,
        },
        &source,
    )
    .await
    .expect("load the probe extension");

    let outcome = host
        .execute_tool("net_tcp_diff", &json!({}).to_string())
        .await
        .expect("execute the probe");
    assert!(!outcome.is_error, "the probe failed: {outcome:?}");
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
    let mut value: Value = serde_json::from_str(include_str!("fixtures/net_tcp_node.json"))
        .expect("the recorded Node baseline parses");
    // The baseline was recorded on macOS (ECONNREFUSED = 61). Linux reports
    // the same connection refusal with its own errno (111); code/name/message
    // are the portable contract, errno is the host OS number.
    #[cfg(target_os = "linux")]
    {
        value["refused"][0][1]["ok"]["errno"] = json!(-(nix::libc::ECONNREFUSED as i64));
    }
    value
}

#[test]
fn node_net_tcp_matches_node_on_every_recorded_case() {
    let expected = recorded();
    let got = rt().block_on(run(permitting()));

    let mut all = Vec::new();
    collect_differences(&expected, &got, "", &mut all);
    assert!(
        all.is_empty(),
        "node:net's socket half diverges from Node at {} path(s):\n{}",
        all.len(),
        all.iter()
            .map(|(path, want, got)| format!("  {path}\n    node: {want}\n    host: {got}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn the_baseline_is_not_trivially_empty() {
    // A differential against a fixture that recorded nothing would pass for
    // any implementation, including a stub. These are the row counts the
    // probe is supposed to produce, so a fixture that silently stops
    // covering a group fails here rather than passing quietly.
    let baseline = recorded();
    for (group, count) in [
        ("connect_args", 16),
        ("server_args", 11),
        ("socket_address", 12),
        ("auto_select_family", 6),
        ("lifecycle", 9),
        ("pause", 1),
        ("refused", 1),
        ("listen_errors", 3),
    ] {
        let rows = baseline[group]
            .as_array()
            .unwrap_or_else(|| panic!("{group} is not a list of rows"));
        assert_eq!(
            rows.len(),
            count,
            "{group} recorded the wrong number of rows"
        );
    }
    let shape = &baseline["shape"];
    assert_eq!(
        shape["module_count"],
        json!(17),
        "node:net publishes 17 names"
    );
    assert_eq!(
        shape["chain"],
        json!([
            "Socket",
            "Duplex",
            "Readable",
            "Stream",
            "EventEmitter",
            "Object"
        ]),
        "a Socket is a Duplex in node, and this host inherits one rather than rebuilding it"
    );
    assert_eq!(shape["stream_is_socket"], json!(true));
    assert_eq!(
        shape["instance_of"],
        json!({"socket": true, "duplex": true, "readable": true, "writable": true})
    );
}

/// The gate, because a socket that ignores `deny_caps: [http]` is a
/// network escape rather than a feature.
///
/// The refusal surfaces as a **tool error**, not as a recorded row, and
/// that is the stronger property: the capability check happens inside the
/// host import, so the throw unwinds out of the extension's own
/// `execute` before the probe can catch it. An extension cannot wrap a
/// denied `connect` in a `try` and carry on, because the thing that threw
/// is the host call rather than a value the module handed it.
#[test]
fn a_denied_http_policy_closes_the_socket_half() {
    let policy = PolicySnapshot::compile(
        &ExtensionPolicy::new(PolicyMode::Permissive).deny_caps([Capability::Http]),
        &HashMap::new(),
    );
    let source = probe_source(include_str!("fixtures/net_tcp_probe.mjs"));
    let outcome = rt().block_on(async {
        let host = host_with(policy).await;
        host.load(
            ExtensionEntry {
                source: PathBuf::from("/tmp/pi_net_tcp/denied.mjs"),
                id: "net_tcp_diff".to_string(),
                label: None,
                package_root: None,
            },
            &source,
        )
        .await
        .expect("load the probe extension");
        host.execute_tool("net_tcp_diff", &json!({}).to_string())
            .await
            .expect("execute the probe")
    });

    assert!(outcome.is_error, "a denied socket must not succeed");
    let text = outcome
        .content
        .iter()
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        text.contains("denied") && text.contains("http"),
        "the refusal should name the capability it was refused: {text}"
    );
}
