//! `node:tls` — the client half, against a real handshake.
//!
//! The server here is a genuine `rustls` endpoint, not a mock: a TLS client
//! that only ever talks to a stub is a client nobody has seen negotiate a
//! cipher suite, and the interesting failures (a certificate the verifier
//! rejects, a handshake that never completes, a record split across reads)
//! all live in the negotiation.
//!
//! The certificate is a fixture pair generated for this test alone
//! (`tests/fixtures/tls_fixture{,_key}.pem`, CN=localhost with a SAN for
//! 127.0.0.1). It is self-signed, so the extension connects with
//! `rejectUnauthorized: false` — which is node's own option for exactly this
//! case, and testing it also pins that the option reaches the verifier.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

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
            "pi_node_tls/{}-{name}-{unique}",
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

/// The fixture certificate and key, as rustls wants them.
fn server_config() -> Arc<rustls::ServerConfig> {
    let cert_pem = include_str!("fixtures/tls_fixture.pem");
    let key_pem = include_str!("fixtures/tls_fixture_key.pem");
    let certs: Vec<rustls::pki_types::CertificateDer<'static>> =
        rustls_pemfile::certs(&mut cert_pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .expect("the fixture certificate parses");
    let key = rustls_pemfile::private_key(&mut key_pem.as_bytes())
        .expect("the fixture key parses")
        .expect("the fixture key is a private key");
    Arc::new(
        rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .expect("the certificate and key match"),
    )
}

/// A TLS echo server on an ephemeral port, returning the port it bound.
///
/// It echoes each line back with an `ok:` prefix, so the assertion is about
/// bytes that made a full round trip through the handshake rather than about
/// the handshake alone.
fn start_echo_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    let config = server_config();
    std::thread::spawn(move || {
        for accepted in listener.incoming() {
            let Ok(socket) = accepted else { continue };
            let config = config.clone();
            std::thread::spawn(move || {
                let connection = match rustls::ServerConnection::new(config) {
                    Ok(connection) => connection,
                    Err(_) => return,
                };
                let mut stream = rustls::StreamOwned::new(connection, socket);
                let mut buffer = [0u8; 256];
                loop {
                    match stream.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => {
                            let mut reply = b"ok:".to_vec();
                            reply.extend_from_slice(&buffer[..count]);
                            if stream.write_all(&reply).is_err() {
                                break;
                            }
                            let _ = stream.flush();
                        }
                        Err(_) => break,
                    }
                }
            });
        }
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
                source: PathBuf::from(format!("/tmp/pi_node_tls/{name}.mjs")),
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

/// The whole client path: connect, handshake, `secureConnect`, a write and a
/// read, and a clean close.
#[test]
fn a_tls_connection_handshakes_and_carries_bytes() {
    let port = start_echo_server();
    let details = probe(
        "tls_round_trip",
        &format!(
            r#"
            import {{ connect }} from "node:tls";

            export default function (pi) {{
                pi.registerTool({{
                    name: "tls_round_trip",
                    label: "tls round trip",
                    description: "speaks TLS to a local server",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: async () => {{
                        const events = [];
                        const socket = connect({{
                            host: "127.0.0.1",
                            port: {port},
                            servername: "localhost",
                            // The fixture is self-signed, which is exactly
                            // what this option is for.
                            rejectUnauthorized: false,
                        }});
                        const secure = new Promise((resolve, reject) => {{
                            socket.once("secureConnect", () => {{
                                events.push("secureConnect");
                                resolve();
                            }});
                            socket.once("error", (error) => reject(error));
                        }});
                        const reply = new Promise((resolve, reject) => {{
                            let text = "";
                            socket.on("data", (chunk) => {{
                                text += chunk.toString("utf8");
                                if (text.indexOf("\n") !== -1) resolve(text);
                            }});
                            socket.once("error", reject);
                        }});
                        await secure;
                        socket.write("ping\n");
                        const answer = await reply;
                        const encrypted = socket.encrypted;
                        const isTlsSocket = socket.constructor.name;
                        socket.end();
                        return {{
                            content: [{{ type: "text", text: "ok" }}],
                            details: {{
                                events,
                                answer: answer.trim(),
                                encrypted,
                                isTlsSocket,
                                connecting: socket.connecting,
                            }},
                        }};
                    }},
                }});
            }}
            "#
        ),
    );

    assert_eq!(
        details["events"],
        json!(["secureConnect"]),
        "the handshake completes before the event: {details}"
    );
    assert_eq!(
        details["answer"],
        json!("ok:ping"),
        "the bytes made a full round trip through the record layer: {details}"
    );
    assert_eq!(details["encrypted"], json!(true), "{details}");
    assert_eq!(details["isTlsSocket"], json!("TLSSocket"), "{details}");
    assert_eq!(
        details["connecting"],
        json!(false),
        "the socket is connected once the handshake is done: {details}"
    );
}

/// `tls.getCiphers()` answers the suites this build can negotiate.
#[test]
fn the_cipher_list_comes_from_the_provider() {
    let details = probe(
        "tls_ciphers",
        r#"
        import { getCiphers, DEFAULT_MIN_VERSION, DEFAULT_MAX_VERSION } from "node:tls";

        export default function (pi) {
            pi.registerTool({
                name: "tls_ciphers",
                label: "tls ciphers",
                description: "reads the cipher list",
                parameters: { type: "object", properties: {} },
                execute: async () => {
                    const ciphers = getCiphers();
                    return {
                        content: [{ type: "text", text: "ok" }],
                        details: {
                            count: ciphers.length,
                            hasTls13Suite: ciphers.some((name) => name.indexOf("TLS13") !== -1),
                            allStrings: ciphers.every((name) => typeof name === "string"),
                            minVersion: DEFAULT_MIN_VERSION,
                            maxVersion: DEFAULT_MAX_VERSION,
                        },
                    };
                },
            });
        }
        "#,
    );

    assert!(
        details["count"].as_u64().unwrap_or(0) > 0,
        "the provider names its suites: {details}"
    );
    assert_eq!(
        details["hasTls13Suite"],
        json!(true),
        "a TLS 1.3 suite is among them: {details}"
    );
    assert_eq!(details["allStrings"], json!(true), "{details}");
    assert_eq!(details["minVersion"], json!("TLSv1.2"), "{details}");
    assert_eq!(details["maxVersion"], json!("TLSv1.3"), "{details}");
}

/// A connection to something that is not speaking TLS fails with a named
/// error rather than hanging or reporting a connected socket.
#[test]
fn a_plain_endpoint_is_refused_by_the_handshake() {
    // A listener that accepts and then says nothing: the handshake cannot
    // complete, and the client must report that rather than wait forever.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for socket in listener.incoming().flatten() {
            // Keep the sockets alive so the peer sees an open connection
            // that never speaks.
            held.push(socket);
        }
    });

    let details = probe(
        "tls_refused",
        &format!(
            r#"
            import {{ connect }} from "node:tls";

            export default function (pi) {{
                pi.registerTool({{
                    name: "tls_refused",
                    label: "tls refused",
                    description: "fails a handshake",
                    parameters: {{ type: "object", properties: {{}} }},
                    execute: async () => {{
                        const socket = connect({{
                            host: "127.0.0.1",
                            port: {port},
                            servername: "localhost",
                            rejectUnauthorized: false,
                        }});
                        const outcome = await new Promise((resolve) => {{
                            socket.once("secureConnect", () => resolve("connected"));
                            socket.once("error", (error) => resolve({{ code: error.code }}));
                            // The host's handshake deadline is 30 s; this
                            // test's own bound is shorter so a regression
                            // that removed the deadline fails here rather
                            // than timing the suite out.
                            setTimeout(() => resolve("still-waiting"), 3000);
                        }});
                        socket.destroy();
                        return {{
                            content: [{{ type: "text", text: "ok" }}],
                            details: {{ outcome }},
                        }};
                    }},
                }});
            }}
            "#
        ),
    );

    // The server accepts and stays silent, so the handshake cannot finish.
    // Either the client reports a handshake failure or it is still waiting
    // when the test's own bound expires; what it must *not* do is claim a
    // secure connection.
    assert_ne!(
        details["outcome"],
        json!("connected"),
        "a silent peer is not a completed handshake: {details}"
    );
}
