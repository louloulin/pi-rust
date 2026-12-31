//! The `node:dns` bridge, exercised through the host: `lookup` reaches the
//! system resolver (`getaddrinfo`), and the record-query half fails by name
//! rather than pretending to answer.
//!
//! The behaviour under test is the *host op* (`dns.lookup`) reached through
//! the module surface — not the shape of the fragment, which the boot-time
//! published-key check already enforces. Loopback is used for the positive
//! cases because `127.0.0.1` and `localhost` resolve without a network, so
//! the test is deterministic offline; the negative case must fail with
//! `ENOTFOUND`, the same `getaddrinfo` error `node:net`'s dial raises.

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

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_node_dns/{}-{name}-{unique}",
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
        // The negative case waits on a real `getaddrinfo` for a name that
        // must not resolve, and the resolver timeout on some hosts is
        // several seconds. The default 5s would race it.
        timeout: Some(Duration::from_secs(60)),
        ..HostOptions::default()
    })
    .await
    .expect("host")
}

fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "dns_probe",
        label: "node:dns probe",
        description: "runs the node:dns bridge probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: async (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: await __pi_dns_probe(),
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
            source: PathBuf::from(format!("/tmp/pi_node_dns/{name}.mjs")),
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

/// One loopback lookup, three ways: the number shorthand for `family`, the
/// `all` array form, and the promise module's single-answer object. The bad
/// name and the refused record query both have to surface as failures rather
/// than shaped answers.
const PROBE: &str = r#"
import dns from "node:dns";
import promises from "node:dns/promises";

async function __pi_dns_probe() {
    const out = {};

    // `lookup(host, cb)` — the callback runs on the microtask queue, so a
    // line after the call must be observed first.
    const ordered = [];
    const single = await new Promise((resolve, reject) => {
        dns.lookup("127.0.0.1", (error, address) => {
            ordered.push("callback");
            if (error) reject(error);
            else resolve(address);
        });
        ordered.push("after");
    });
    out.single = single;
    out.order = ordered;

    // `lookup(host, { all: true }, cb)` — the form pi-web-access uses for
    // its SSRF check. Every loopback answer is IPv4.
    out.callbackAll = await new Promise((resolve, reject) => {
        dns.lookup("127.0.0.1", { all: true }, (error, addresses) => {
            if (error) reject(error);
            else resolve(addresses);
        });
    });

    // The promise form, run for real.
    out.promiseAll = await promises.lookup("127.0.0.1", { all: true });
    out.promiseSingle = await promises.lookup("127.0.0.1");

    // A name that cannot resolve must raise `ENOTFOUND`, not answer.
    try {
        await promises.lookup("host.invalid.test.pi-rust");
        out.badName = "resolved";
    } catch (error) {
        out.badName = error && error.code;
    }

    // The record-query half is a named failure rather than a shaped lie.
    try {
        dns.resolve4("example.com");
        out.resolve4 = "answered";
    } catch (error) {
        out.resolve4 = error && error.message;
    }

    // The flags live on `node:dns` only, with Node's integer values.
    out.flags = [dns.ADDRCONFIG, dns.ALL, dns.V4MAPPED];
    out.resultOrder = dns.getDefaultResultOrder();
    out.promiseHasFlags = promises.ALL === undefined;

    return out;
}
"#;

#[test]
fn lookup_reaches_the_system_resolver_and_records_fail_by_name() {
    let details = rt().block_on(probe("dns_probe", &probe_source(PROBE)));

    // The callback form returns `{ address, family }` and runs after the
    // calling frame, the way Node orders it.
    assert_eq!(
        details["single"],
        json!({ "address": "127.0.0.1", "family": 4 }),
        "{details:#?}"
    );
    assert_eq!(
        details["order"],
        json!(["after", "callback"]),
        "{details:#?}"
    );

    // The `all` array form resolves every address, each with its family,
    // through both the callback and the promise surface.
    assert_eq!(
        details["callbackAll"],
        json!([{ "address": "127.0.0.1", "family": 4 }])
    );
    assert_eq!(
        details["promiseAll"],
        json!([{ "address": "127.0.0.1", "family": 4 }])
    );
    assert_eq!(
        details["promiseSingle"],
        json!({ "address": "127.0.0.1", "family": 4 })
    );

    // A name that cannot resolve must fail with `getaddrinfo`'s code.
    assert_eq!(details["badName"], json!("ENOTFOUND"), "{details:#?}");

    // The record-query half throws a message naming what is missing.
    let resolve4 = details["resolve4"].as_str().unwrap_or_default();
    assert!(
        resolve4.contains("DNS-record backend"),
        "resolve4 should name the missing backend, got {resolve4:?}"
    );

    // The three hints are `node:dns`-only, with Node's integer values, and
    // the default result order is the one the system resolver can honour.
    assert_eq!(details["flags"], json!([1024, 256, 2048]));
    assert_eq!(details["resultOrder"], json!("verbatim"));
    assert_eq!(details["promiseHasFlags"], json!(true));
}
