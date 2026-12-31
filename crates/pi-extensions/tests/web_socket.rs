//! `WebSocket` / `CloseEvent` — the differential gate and the live round
//! trip for the W3 slice of the Web-platform plan.
//!
//! The corpus references `WebSocket` 23 times and `CloseEvent` 23 times,
//! and almost all of it is feature detection plus one real client
//! (`undici`'s, which the extension ships rather than uses). So the
//! surface that has to be right is the constructor, the URL and
//! subprotocol refusals, the `readyState` machine and the event classes —
//! not throughput.
//!
//! # Why a fixture and not assertions
//!
//! Node's `WebSocket` is undici's, and its handshake validation is
//! *stricter than RFC 6455* in two places that a spec reading would get
//! wrong:
//!
//! * a client that offered subprotocols and a server that selected none
//!   fails the connection (`"Server did not respond with sent
//!   protocols."`), where the RFC lets a server decline every offer;
//! * the selected subprotocol is compared as one whole header value
//!   against the offers, so `"a, b"` never matches.
//!
//! And its WebIDL conversions are not the intuitive ones:
//! `close()`'s code is `unsigned short` *with `Clamp`* (so `close(-1)` is
//! code `0`, refused as `"invalid code"`), while `CloseEvent`'s code is
//! `unsigned short` *without* a flag (so `code: -1` stays `-1`). A reason
//! of 123 bytes is allowed and 124 is not, despite the message that says
//! "less than 123".
//!
//! `fixtures/web_socket_probe.mjs` records all of it on node v24.16.0;
//! this test replays the same probe inside the host and diffs leaf by
//! leaf, so a divergence names the exact path.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::{json, Value};

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

/// A unique scratch directory, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_web_socket/{}-{name}-{unique}",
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

/// The probe, plus the tool the test drives it through. The probe is a real
/// ES module (`export async function probe`), so this also exercises the
/// loader rather than a hand-built context.
fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "web_socket_diff",
        label: "Web socket differential",
        description: "runs the WebSocket/CloseEvent differential probe",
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
            source: PathBuf::from(format!("/tmp/pi_web_socket/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool("web_socket_diff", &json!({}).to_string())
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

/// Every path this host is known not to match node on, each with its cause.
///
/// The list is checked in both directions, like `tests/web_binary.rs`: a
/// difference that is not here fails the test, and a row here that no
/// longer describes a real difference fails it too.
const ACCEPTED: &[(&str, &str)] = &[
    // Node's `WebSocket` keeps its state in ECMAScript private fields,
    // which are own *symbols*: four of them (`kEvents`, the two listener
    // warnings, and `kHandlers`). This host keeps the same state in a
    // `WeakMap`, so the instance has no own symbols at all. Own *string*
    // keys are `[]` either way, and no extension can address a private
    // field it does not own, so the divergence is unobservable except to
    // `Object.getOwnPropertySymbols`.
    (
        "/methods/ownSymbols",
        "node's four private slots vs this host's WeakMap",
    ),
    // `uncovered/readableStreamUndefined` used to be here for the same
    // reason `Blob.prototype.stream` was in `tests/web_binary.rs`: streams
    // were W7 and unbuilt, so `typeof globalThis.ReadableStream` was
    // `"undefined"` here and `"object"` in node. W7 landed
    // (`src/web_streams.rs`, gate `tests/web_streams.rs`), the probe now
    // reports it present, and the row stopped diverging. Removing it is
    // what keeps the assertion below honest — a stale accepted row is
    // worse than no row, because it hides the next real divergence behind
    // a reason that no longer describes anything.
];

/// The reason `path` is allowed to differ, if it is.
fn accepted_divergence(path: &str) -> Option<&'static str> {
    ACCEPTED
        .iter()
        .find(|(accepted, _)| *accepted == path)
        .map(|(_, reason)| *reason)
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/web_socket_node.json")).expect("baseline parses")
}

#[test]
fn websocket_and_close_event_match_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/web_socket_probe.mjs"));
    let got = rt().block_on(probe("web_socket_diff", &source));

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
        "WebSocket / CloseEvent diverge from node at {} path(s):\n{}",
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
            "the accepted divergence `{reason}` is no longer needed: {path}"
        );
    }
}

/// The recording is only meaningful if the probe actually observed node's
/// surface: an empty or truncated object would diff clean against itself.
#[test]
fn the_recording_covers_the_whole_probe() {
    let expected = recorded();
    let keys = expected.as_object().expect("recording is an object");
    for required in [
        "shape",
        "urls",
        "protocols",
        "closeEvents",
        "methods",
        "uncovered",
    ] {
        assert!(
            keys.contains_key(required),
            "the recording lost `{required}`"
        );
    }
    for required in ["plain", "http", "fragment", "ftp"] {
        assert!(
            expected["urls"][required].is_object(),
            "the recording lost the `{required}` URL case"
        );
    }
    for required in ["duplicate", "duplicateCase", "spaceEntry", "symbolEntry"] {
        assert!(
            expected["protocols"][required].is_object(),
            "the recording lost the `{required}` protocol case"
        );
    }
}

// ---------------------------------------------------------------------------
// The live round trip
//
// The differential probe is deliberately construct-time only, so it cannot
// see `open`, a text frame, a binary frame or a clean close. This half
// starts a real `tungstenite` server on a loopback port and drives the
// host's client against it, which is the only way to check that the
// socket thread, the event queue and the prelude's pump agree.
// ---------------------------------------------------------------------------

/// A server that completes the handshake, selects the first offered
/// subprotocol, sends one text frame, one binary frame, and then closes
/// cleanly with 1000 / `"bye"`.
///
/// Selecting a subprotocol is not optional: node fails the connection when
/// the client offered one and the server selected none, and this host now
/// reproduces that, so a server that stayed silent would never reach the
/// frames below.
// `accept_hdr`'s callback returns `Result<Response, ErrorResponse>`, and
// `ErrorResponse` is a 136-byte struct this closure never constructs. The
// lint is about hot error paths, and a handshake callback that always
// answers `Ok` is not one.
#[allow(clippy::result_large_err)]
fn echo_server() -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let address = listener.local_addr().expect("local addr");
    let handle = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept one client");
        let mut socket = tungstenite::accept_hdr(
            stream,
            |request: &tungstenite::handshake::server::Request,
             mut response: tungstenite::handshake::server::Response| {
                if let Some(offered) = request.headers().get("Sec-WebSocket-Protocol") {
                    let first = offered
                        .to_str()
                        .unwrap_or("")
                        .split(',')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if !first.is_empty() {
                        if let Ok(value) = tungstenite::http::HeaderValue::from_str(&first) {
                            response
                                .headers_mut()
                                .insert("Sec-WebSocket-Protocol", value);
                        }
                    }
                }
                Ok(response)
            },
        )
        .expect("handshake");
        socket
            .send(tungstenite::Message::text("hello"))
            .expect("text frame");
        socket
            .send(tungstenite::Message::binary(vec![1u8, 2, 3]))
            .expect("binary frame");
        std::thread::sleep(Duration::from_millis(20));
        socket
            .close(Some(tungstenite::protocol::CloseFrame {
                code: 1000u16.into(),
                reason: "bye".into(),
            }))
            .expect("close frame");
        // Read the client's close reply before dropping the socket, so the
        // teardown is the clean handshake and not a reset.
        let _ = socket.read();
    });
    (address, handle)
}

/// A server that completes the handshake and selects *no* subprotocol, and
/// then does nothing: node's client fails the connection on its own.
fn silent_server() -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let address = listener.local_addr().expect("local addr");
    let handle = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept one client");
        let _socket = tungstenite::accept(stream).expect("handshake");
        std::thread::sleep(Duration::from_millis(200));
    });
    (address, handle)
}

/// The extension the live tests drive: connect, record every event, resolve
/// on `close`.
fn live_source() -> String {
    r#"
export default function (pi) {
    pi.registerTool({
        name: "ws_live",
        label: "WebSocket live",
        description: "opens one WebSocket and reports what happened",
        parameters: {
            type: "object",
            properties: { url: { type: "string" }, binaryType: { type: "string" } },
            required: ["url"],
        },
        execute: async (_toolCallId, params, _signal, _onUpdate, _ctx) => {
            const events = [];
            const ws = new WebSocket(params.url, ["chat.v1", "mcp"]);
            if (params.binaryType) ws.binaryType = params.binaryType;
            const finished = new Promise((resolve) => {
                ws.onclose = (event) => {
                    events.push({
                        kind: "close",
                        ctor: event.constructor.name,
                        code: event.code,
                        reason: event.reason,
                        wasClean: event.wasClean,
                        readyState: ws.readyState,
                    });
                    resolve();
                };
            });
            ws.onopen = () => events.push({
                kind: "open",
                ctor: arguments0(ws),
                readyState: ws.readyState,
                protocol: ws.protocol,
                extensions: ws.extensions,
            });
            ws.onmessage = (event) => events.push({
                kind: "message",
                ctor: event.constructor.name,
                data: typeof event.data === "string"
                    ? { text: event.data }
                    : typeof Blob === "function" && event.data instanceof Blob
                        ? { blob: event.data.size, mime: event.data.type }
                        : { bytes: Array.from(new Uint8Array(event.data)) },
            });
            ws.onerror = (event) => events.push({
                kind: "error",
                ctor: event.constructor.name,
                message: event.message,
                error: event.error ? event.error.constructor.name : null,
            });
            await finished;
            return {
                content: [{ type: "text", text: "ok" }],
                details: { events, readyState: ws.readyState, bufferedAmount: ws.bufferedAmount },
            };
        },
    });
}
function arguments0(ws) {
    return Object.prototype.toString.call(ws).slice(8, -1);
}
"#
    .to_string()
}

async fn run_live(name: &str, url: &str, binary_type: Option<&str>) -> Value {
    let scratch = Scratch::new(name);
    let host = host_in(&scratch.as_str()).await;
    host.load(
        ExtensionEntry {
            source: PathBuf::from(format!("/tmp/pi_web_socket/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        &live_source(),
    )
    .await
    .expect("load live extension");

    let outcome = host
        .execute_tool(
            "ws_live",
            &json!({ "url": url, "binaryType": binary_type }).to_string(),
        )
        .await
        .expect("execute live probe");
    assert!(!outcome.is_error, "{outcome:?}");
    outcome.details.expect("details")
}

#[test]
fn a_live_socket_delivers_text_binary_and_a_clean_close() {
    let (address, server) = echo_server();
    let url = format!("ws://{address}/socket");
    let details = rt().block_on(run_live("ws_live_blob", &url, None));
    let _ = server.join();

    assert_eq!(
        details["events"],
        json!([
            {
                "kind": "open",
                "ctor": "WebSocket",
                "readyState": 1,
                "protocol": "chat.v1",
                "extensions": "",
            },
            { "kind": "message", "ctor": "MessageEvent", "data": { "text": "hello" } },
            { "kind": "message", "ctor": "MessageEvent", "data": { "blob": 3, "mime": "" } },
            {
                "kind": "close",
                "ctor": "CloseEvent",
                "code": 1000,
                "reason": "bye",
                "wasClean": true,
                "readyState": 3,
            },
        ]),
        "{details}"
    );
    assert_eq!(details["readyState"], json!(3));
    assert_eq!(details["bufferedAmount"], json!(0));
}

#[test]
fn binary_type_arraybuffer_changes_the_frame_class() {
    let (address, server) = echo_server();
    let url = format!("ws://{address}/socket");
    let details = rt().block_on(run_live("ws_live_arraybuffer", &url, Some("arraybuffer")));
    let _ = server.join();

    let messages: Vec<&Value> = details["events"]
        .as_array()
        .expect("events")
        .iter()
        .filter(|event| event["kind"] == json!("message"))
        .collect();
    assert_eq!(messages.len(), 2, "{details}");
    assert_eq!(messages[0]["data"], json!({ "text": "hello" }));
    // The same three bytes, as an `ArrayBuffer` rather than a `Blob`.
    assert_eq!(messages[1]["data"], json!({ "bytes": [1, 2, 3] }));
}

#[test]
fn a_server_that_declines_every_subprotocol_fails_the_connection() {
    let (address, server) = silent_server();
    let url = format!("ws://{address}/socket");
    let details = rt().block_on(run_live("ws_live_silent", &url, None));
    let _ = server.join();

    let events = details["events"].as_array().expect("events");
    assert_eq!(events.len(), 2, "{details}");
    assert_eq!(events[0]["kind"], json!("error"));
    assert_eq!(events[0]["ctor"], json!("ErrorEvent"));
    assert_eq!(events[1]["kind"], json!("close"));
    assert_eq!(events[1]["code"], json!(1006));
    assert_eq!(events[1]["wasClean"], json!(false));
    assert_eq!(details["readyState"], json!(3));
}
