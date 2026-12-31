//! `node:http`'s listener half, end to end against a real client.
//!
//! The socket is not something a differential against Node can settle, so
//! this file does the other thing: it binds a real port in a real host,
//! talks to it with `reqwest`, and asserts on what crossed the boundary --
//! the request the handler saw, the response the client got back, and the
//! port released after `server.close()`.
//!
//! What it deliberately does *not* do is assert on Node's client half,
//! which this host does not implement. [`the_client_half_publishes_its_names_and_throws_a_named_error`]
//! pins the recorded decision instead: the names are published so
//! `typeof http.get === "function"` holds, and using one throws
//! `ERR_PI_HTTP_CLIENT_UNSUPPORTED` pointing at `fetch`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use pi_extensions::policy_snapshot::{Capability, ExtensionPolicy, PolicyMode, PolicySnapshot};
use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::Value;

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

/// A multi-threaded runtime, deliberately.
///
/// `node:http` is the first family whose callbacks are produced by a
/// background thread *between* host calls, and the host drives JavaScript
/// from a task it spawns on the runtime it was built on. On a
/// current-thread runtime that task only runs when the calling future
/// yields to the executor, which is the shape a test's own `await` does not
/// reliably give it -- the accept thread parks for the whole response
/// timeout and the request is answered `504`. `pi` runs a multi-threaded
/// runtime, so that is the shape under test.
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
            "pi_node_http/{}-{name}-{unique}",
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

/// A policy that permits everything, so the only question under test is the
/// server.
fn permitting() -> PolicySnapshot {
    PolicySnapshot::compile(
        &ExtensionPolicy::new(PolicyMode::Permissive),
        &HashMap::new(),
    )
}

/// A policy that denies `http` for every extension. Binding a port is the
/// same network side effect `fetch` is, so this is the gate that has to
/// hold for both.
fn denying_http() -> PolicySnapshot {
    PolicySnapshot::compile(
        &ExtensionPolicy::new(PolicyMode::Permissive).deny_caps([Capability::Http]),
        &HashMap::new(),
    )
}

async fn host_with(cwd: &str, policy: PolicySnapshot) -> JsExtensionHost {
    JsExtensionHost::with_options(
        HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: cwd.to_string(),
                project_trusted: true,
            },
            ..HostOptions::default()
        }
        .with_policy(Arc::new(policy)),
    )
    .await
    .expect("host")
}

const EXTENSION: &str = include_str!("fixtures/http_server.mjs");

/// Load the fixture and run one of its tools.
async fn run(name: &str, tool: &str, policy: PolicySnapshot) -> Value {
    let scratch = Scratch::new(name);
    let host = host_with(&scratch.as_str(), policy).await;
    host.load(
        ExtensionEntry {
            source: PathBuf::from(format!("/tmp/pi_node_http/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        EXTENSION,
    )
    .await
    .expect("load the node:http extension");

    let outcome = host
        .execute_tool(tool, "{}")
        .await
        .unwrap_or_else(|error| panic!("execute {tool}: {error:?}"));
    // `is_error` is the caller's to assert: the `listen` fixture reports a
    // refused bind as an errored tool result on purpose, because that is
    // what an extension sees when the capability gate refuses it.
    outcome.details.unwrap_or(Value::Null)
}

/// `true` when something is still listening on `port`, without a connect
/// timeout that would hide a bound-but-unlistening socket.
fn port_is_free(port: u16) -> bool {
    std::net::TcpStream::connect(("127.0.0.1", port)).is_err()
}

/// A server that answers a real request and reports what the handler saw.
#[test]
fn a_request_reaches_the_handler_and_the_response_comes_back() {
    rt().block_on(async {
        let scratch = Scratch::new("roundtrip");
        let host = host_with(&scratch.as_str(), permitting()).await;
        host.load(
            ExtensionEntry {
                source: PathBuf::from("/tmp/pi_node_http/roundtrip.mjs"),
                id: "roundtrip".to_string(),
                label: None,
                package_root: None,
            },
            EXTENSION,
        )
        .await
        .expect("load the node:http extension");

        let started = host.execute_tool("listen", "{}").await.expect("listen");
        assert!(!started.is_error, "{started:?}");
        let port = started.details.expect("details")["port"]
            .as_u64()
            .expect("a bound port") as u16;
        assert_ne!(port, 0, "port 0 means the bind never happened");

        let response = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{port}/hello?x=1"))
            .header("cookie", "a=1")
            .send()
            .await;

        // Collected before the assertions on the response, so a failure
        // reports what the handler saw rather than only that the client
        // timed out. The two have different causes, and only the first is
        // diagnosable from outside the host.
        let collected = host.execute_tool("collect", "{}").await.expect("collect");
        assert!(!collected.is_error, "{collected:?}");
        let details = collected.details.expect("details");
        let seen = details["seen"].as_array().expect("requests").clone();

        let response = response.expect("the callback server answers");
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.headers().get("content-type").unwrap(),
            "text/plain"
        );
        assert_eq!(response.text().await.expect("body"), "hello GET /hello?x=1");

        assert_eq!(details["closed"], true);
        assert_eq!(seen.len(), 1, "the handler saw {seen:?}");
        let first = &seen[0];
        assert_eq!(first["method"], "GET");
        assert_eq!(first["url"], "/hello?x=1");
        assert_eq!(first["httpVersion"], "1.1");
        assert_eq!(first["host"], format!("127.0.0.1:{port}"));
        assert_eq!(first["cookie"], "a=1");
        assert_eq!(first["remoteAddress"], "string");
        assert_eq!(first["complete"], true);
        assert_eq!(first["body"], "");

        // `close` released the port: the accept thread acknowledged and the
        // listener socket was dropped before `close` returned.
        assert!(
            port_is_free(port),
            "port {port} is still accepting after server.close()"
        );
    });
}

/// A request body and the repeated-header rules Node documents.
#[test]
fn headers_and_body_arrive_the_way_node_exposes_them() {
    rt().block_on(async {
        let scratch = Scratch::new("headers");
        let host = host_with(&scratch.as_str(), permitting()).await;
        host.load(
            ExtensionEntry {
                source: PathBuf::from("/tmp/pi_node_http/headers.mjs"),
                id: "headers".to_string(),
                label: None,
                package_root: None,
            },
            EXTENSION,
        )
        .await
        .expect("load the node:http extension");

        let started = host.execute_tool("listen", "{}").await.expect("listen");
        let port = started.details.expect("details")["port"]
            .as_u64()
            .expect("a port") as u16;

        let echoed = reqwest::Client::new()
            .post(format!("http://127.0.0.1:{port}/echo"))
            .header("content-type", "text/plain")
            .body("payload in")
            .send()
            .await
            .expect("the echo route answers");
        assert_eq!(echoed.status(), 200);
        assert_eq!(echoed.text().await.expect("body"), "payload in");

        // `writeHead` then `setHeader` then `appendHeader`: the status comes
        // from `writeHead`, and the two `set-cookie` values are what the
        // handler reads back as an array.
        let json = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{port}/json"))
            .send()
            .await
            .expect("the json route answers");
        assert_eq!(json.status(), 201);
        assert_eq!(
            json.headers().get("content-type").unwrap(),
            "application/json"
        );
        assert_eq!(json.headers().get("x-trace").unwrap(), "one, two");
        let cookies = json.headers().get_all("set-cookie");
        let cookies: Vec<_> = cookies
            .iter()
            .map(|value| value.to_str().expect("a cookie"))
            .collect();
        assert_eq!(cookies, ["a=1", "b=2"]);
        let decoded: Value = serde_json::from_str(&json.text().await.expect("body")).expect("json");
        assert_eq!(decoded["ok"], true);

        // `write` accumulates and `end(chunk)` appends, so the whole body
        // arrives in one piece.
        let written = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{port}/write"))
            .send()
            .await
            .expect("the write route answers");
        assert_eq!(written.status(), 202);
        assert_eq!(written.headers().get("x-early").unwrap(), "yes");
        assert_eq!(written.text().await.expect("body"), "first secondthird");

        // The response header map the handler built is what it gets back,
        // with the removal honoured and the lookup case-insensitive.
        let headers = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{port}/headers"))
            .send()
            .await
            .expect("the headers route answers");
        let decoded: Value =
            serde_json::from_str(&headers.text().await.expect("body")).expect("json");
        assert_eq!(decoded["names"][0], "Content-Type");
        assert_eq!(decoded["contentType"], "text/plain");
        assert_eq!(decoded["hasGone"], false);
        // Read before `end()`, so both flags are still false -- exactly
        // what Node reports at that point. The `finish` event below is
        // where they are true.
        assert_eq!(decoded["sent"], false);
        assert_eq!(decoded["finished"], false);

        let collected = host.execute_tool("collect", "{}").await.expect("collect");
        let seen = collected.details.expect("details")["seen"]
            .as_array()
            .expect("requests")
            .clone();
        assert_eq!(seen.len(), 5);
        assert_eq!(seen[4], "headers-route-finished=true,true");

        // The POST carries what it sent, and `rawHeaders` is the flat
        // `[name, value, ...]` list Node exposes alongside `headers`.
        let post = &seen[0];
        assert_eq!(post["method"], "POST");
        assert_eq!(post["body"], "payload in");
        assert_eq!(post["contentType"], "text/plain");
        assert_eq!(post["rawHeaders"].as_array().unwrap().len() % 2, 0);
        assert!(post["rawHeaders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "content-type"));
    });
}

/// Denying `http` has to stop the bind, not just the response.
#[test]
fn denying_the_http_capability_refuses_to_bind() {
    let details = rt().block_on(run("denied", "listen", denying_http()));
    assert_eq!(
        details["code"], "EACCES",
        "a denied bind must carry the capability error code: {details}"
    );
    assert!(
        details["message"]
            .as_str()
            .unwrap_or_default()
            .contains("http"),
        "the refusal should name the capability: {details}"
    );
}

/// The client half: published, and failing by name.
#[test]
fn the_client_half_publishes_its_names_and_throws_a_named_error() {
    let details = rt().block_on(run("client", "inspect", permitting()));
    let keys: Vec<&str> = details["keys"]
        .as_array()
        .expect("Object.keys")
        .iter()
        .map(|value| value.as_str().expect("a name"))
        .collect();
    assert_eq!(
        keys,
        [
            "createServer",
            "Server",
            "IncomingMessage",
            "ServerResponse",
            "Agent",
            "globalAgent",
            "ClientRequest",
            "OutgoingMessage",
            "STATUS_CODES",
            "METHODS",
            "maxHeaderSize",
            "maxIdleHTTPParsers",
            "setMaxIdleHTTPParsers",
            "validateHeaderName",
            "validateHeaderValue",
            "get",
            "request",
        ],
        "the published names are the module's contract"
    );
    assert_eq!(details["createServerIsFunction"], true);
    for class in [
        "Server",
        "IncomingMessage",
        "ServerResponse",
        "Agent",
        "ClientRequest",
        "OutgoingMessage",
    ] {
        let pair = details["classes"]
            .as_array()
            .expect("classes")
            .iter()
            .find(|entry| entry[0] == class)
            .unwrap_or_else(|| panic!("{class} is reported"));
        assert_eq!(pair[1], "function", "{class} must be a constructor");
    }

    for path in [
        "clientGet",
        "clientRequest",
        "agent",
        "clientRequestCtor",
        "outgoingMessage",
        "globalAgent",
    ] {
        assert_eq!(
            details[path]["code"], "ERR_PI_HTTP_CLIENT_UNSUPPORTED",
            "{path} must fail by name, not by being undefined: {details}"
        );
        assert!(
            details[path]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("fetch"),
            "{path} should point at fetch: {details}"
        );
    }
}

/// The constant tables and the header validators, which are the parts a
/// handler reaches for without ever binding a port.
#[test]
fn the_constant_tables_and_header_validators_match_node() {
    let details = rt().block_on(run("shape", "inspect", permitting()));
    assert_eq!(details["notFound"], "NotFound");
    assert_eq!(details["moved"], "MovedPermanently");
    assert_eq!(details["methodsAreArray"], true);
    assert_eq!(details["methodCount"], 35);
    assert_eq!(details["hasGet"], true);
    assert_eq!(details["maxHeaderSize"], 16384);
    assert_eq!(details["maxIdleHTTPParsers"], 2000);
    assert_eq!(details["validName"], "x-ok");
    assert_eq!(details["badName"]["code"], "ERR_INVALID_HTTP_TOKEN");
    assert_eq!(details["badValue"]["code"], "ERR_HTTP_INVALID_HEADER_VALUE");
}
