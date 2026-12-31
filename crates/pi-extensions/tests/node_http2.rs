//! `node:http2` — the client half, against a real HTTP/2 server.
//!
//! The server is the `h2` crate's own, so the test exercises a real
//! connection preface, a real SETTINGS exchange and a real HPACK-decoded
//! header block — the parts a stub would skip and the parts that break.
//!
//! The session is cleartext (`http://`), which is HTTP/2 with prior
//! knowledge: no TLS setup in the test, and the same code path the host uses
//! for `http2.connect` over an `http://` authority. The TLS half is covered
//! by `node_tls.rs`, which negotiates ALPN `h2` against the same rustls
//! build.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::json;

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
            "pi_node_http2/{}-{name}-{unique}",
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

/// An HTTP/2 server that answers every request with a fixed body.
///
/// It runs on its own runtime and thread, returns the port it bound, and
/// serves until the test process ends — a short-lived test does not need a
/// shutdown handshake, and adding one would be a second thing to get wrong.
fn start_h2_server(body: &'static str) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    listener
        .set_nonblocking(true)
        .expect("the listener can be non-blocking");
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("server runtime");
        runtime.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).expect("adopt the listener");
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    continue;
                };
                tokio::spawn(async move {
                    let Ok(mut connection) = h2::server::handshake(socket).await else {
                        return;
                    };
                    while let Some(accepted) = connection.accept().await {
                        let Ok((request, mut respond)) = accepted else {
                            break;
                        };
                        // The request's own headers are read so the test can
                        // assert the client sent the pseudo-headers HTTP/2
                        // requires — a request without them is refused by the
                        // protocol, not by this handler.
                        // `h2` reconstructs the request line from the
                        // pseudo-headers, so the path is on the URI and not
                        // in the header map — which is also how node's own
                        // `http2` server exposes it.
                        let path = request.uri().path().to_string();
                        let reply = if path == "/missing" {
                            "not found"
                        } else {
                            body
                        };
                        let response = http::Response::builder()
                            .status(if path == "/missing" { 404 } else { 200 })
                            .header("content-type", "text/plain")
                            .header("x-path", path)
                            .body(())
                            .expect("a valid response");
                        let Ok(mut stream) = respond.send_response(response, false) else {
                            break;
                        };
                        let _ = stream.send_data(reply.into(), true);
                    }
                });
            }
        });
    });
    port
}

/// Run one probe extension and return its `details`.
fn probe(name: &str, source: &str) -> serde_json::Value {
    rt().block_on(async {
        let scratch = Scratch::new(name);
        let host = JsExtensionHost::with_options(HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: scratch.as_str(),
                project_trusted: true,
            },
            ..HostOptions::default()
        })
        .await
        .expect("host");
        host.load(
            ExtensionEntry {
                source: PathBuf::from(format!("/tmp/pi_node_http2/{name}.mjs")),
                id: name.to_string(),
                label: None,
                package_root: None,
            },
            source,
        )
        .await
        .expect("load probe extension");
        let outcome = host
            .execute_tool(name, &json!({ "dir": scratch.as_str() }).to_string())
            .await
            .expect("execute probe");
        assert!(!outcome.is_error, "{outcome:?}");
        outcome.details.expect("details")
    })
}

/// A request, its response headers and its body, over a real connection.
#[test]
fn a_request_gets_its_response_over_a_real_http2_connection() {
    let port = start_h2_server("hello from h2");
    let details = probe(
        "http2_get",
        &format!(
            r#"
            import {{ connect }} from "node:http2";

            export default function (pi) {{
                pi.registerTool({{
                    name: "http2_get",
                    label: "http2 get",
                    description: "requests over HTTP/2",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: async () => {{
                        const session = connect("http://127.0.0.1:{port}");
                        const connected = new Promise((resolve, reject) => {{
                            session.once("connect", resolve);
                            session.once("error", reject);
                        }});
                        await connected;

                        const stream = session.request({{
                            ":method": "GET",
                            ":path": "/hello",
                            ":scheme": "http",
                            ":authority": "127.0.0.1:{port}",
                        }});
                        let status = 0;
                        let headers = null;
                        let body = "";
                        const done = new Promise((resolve, reject) => {{
                            stream.on("response", (responseHeaders, responseStatus) => {{
                                headers = responseHeaders;
                                status = responseStatus;
                            }});
                            stream.on("data", (chunk) => {{
                                body += chunk.toString("utf8");
                            }});
                            stream.on("end", resolve);
                            stream.on("error", reject);
                        }});
                        stream.end();
                        await done;
                        session.close();

                        return {{
                            content: [{{ type: "text", text: "ok" }}],
                            details: {{
                                status,
                                body,
                                contentType: headers === null ? null : headers["content-type"],
                                pathHeader: headers === null ? null : headers["x-path"],
                                sessionClosed: session.closed,
                                streamIsHttp2: stream.constructor.name,
                            }},
                        }};
                    }},
                }});
            }}
            "#
        ),
    );

    assert_eq!(details["status"], json!(200), "{details}");
    assert_eq!(
        details["body"],
        json!("hello from h2"),
        "the response body crossed the stream: {details}"
    );
    assert_eq!(details["contentType"], json!("text/plain"), "{details}");
    assert_eq!(
        details["pathHeader"],
        json!("/hello"),
        "the server saw the :path the client sent: {details}"
    );
    assert_eq!(
        details["streamIsHttp2"],
        json!("ClientHttp2Stream"),
        "{details}"
    );
    assert_eq!(details["sessionClosed"], json!(true), "{details}");
}

/// Two requests on one session, which is the point of HTTP/2: the streams
/// multiplex over a single connection.
#[test]
fn two_requests_share_one_session() {
    let port = start_h2_server("shared");
    let details = probe(
        "http2_two_streams",
        &format!(
            r#"
            import {{ connect }} from "node:http2";

            function request(session, path) {{
                return new Promise((resolve, reject) => {{
                    const stream = session.request({{
                        ":method": "GET",
                        ":path": path,
                        ":scheme": "http",
                        ":authority": "127.0.0.1:{port}",
                    }});
                    let status = 0;
                    let body = "";
                    stream.on("response", (headers, responseStatus) => {{
                        status = responseStatus;
                    }});
                    stream.on("data", (chunk) => {{
                        body += chunk.toString("utf8");
                    }});
                    stream.on("end", () => resolve({{ status, body, id: stream.id }}));
                    stream.on("error", reject);
                    stream.end();
                }});
            }}

            export default function (pi) {{
                pi.registerTool({{
                    name: "http2_two_streams",
                    label: "http2 two streams",
                    description: "multiplexes two requests",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: async () => {{
                        const session = connect("http://127.0.0.1:{port}");
                        await new Promise((resolve, reject) => {{
                            session.once("connect", resolve);
                            session.once("error", reject);
                        }});
                        const [first, second] = await Promise.all([
                            request(session, "/one"),
                            request(session, "/two"),
                        ]);
                        session.close();
                        return {{
                            content: [{{ type: "text", text: "ok" }}],
                            details: {{ first, second }},
                        }};
                    }},
                }});
            }}
            "#
        ),
    );

    assert_eq!(details["first"]["status"], json!(200), "{details}");
    assert_eq!(details["first"]["body"], json!("shared"), "{details}");
    assert_eq!(details["second"]["status"], json!(200), "{details}");
    assert_ne!(
        details["first"]["id"], details["second"]["id"],
        "each request is its own stream: {details}"
    );
}

/// A `404` is a response, not an error — the distinction a caller branches on.
#[test]
fn a_not_found_response_is_delivered_as_a_response() {
    let port = start_h2_server("body");
    let details = probe(
        "http2_404",
        &format!(
            r#"
            import {{ connect }} from "node:http2";

            export default function (pi) {{
                pi.registerTool({{
                    name: "http2_404",
                    label: "http2 404",
                    description: "reads a 404",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: async () => {{
                        const session = connect("http://127.0.0.1:{port}");
                        await new Promise((resolve, reject) => {{
                            session.once("connect", resolve);
                            session.once("error", reject);
                        }});
                        const result = await new Promise((resolve, reject) => {{
                            const stream = session.request({{
                                ":method": "GET",
                                ":path": "/missing",
                                ":scheme": "http",
                                ":authority": "127.0.0.1:{port}",
                            }});
                            let status = 0;
                            let body = "";
                            let errorCode = null;
                            stream.on("response", (headers, responseStatus) => {{
                                status = responseStatus;
                            }});
                            stream.on("data", (chunk) => {{ body += chunk.toString("utf8"); }});
                            stream.on("end", () => resolve({{ status, body, errorCode }}));
                            stream.on("error", (error) => {{ errorCode = error.code; resolve({{ status, body, errorCode }}); }});
                            stream.end();
                        }});
                        session.close();
                        return {{
                            content: [{{ type: "text", text: "ok" }}],
                            details: result,
                        }};
                    }},
                }});
            }}
            "#
        ),
    );

    assert_eq!(
        details["status"],
        json!(404),
        "a 404 arrives through `response`, not `error`: {details}"
    );
    assert_eq!(details["body"], json!("not found"), "{details}");
    assert_eq!(
        details["errorCode"],
        json!(null),
        "no error was emitted for it: {details}"
    );
}
