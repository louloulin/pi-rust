//! `node:process` differential against real Node.
//!
//! The twelfth `node:*` module to move out of `runtime/prelude.mjs` into
//! Rust. `fixtures/process_probe.mjs` runs verbatim here and under `node`
//! v24.16.0, which recorded `fixtures/process_node.json`.
//!
//! The probe records *relations* rather than the live numbers: `uid ===
//! euid`, `argv[0] === execPath`, `hrtime`'s second element in `[0, 1e9)`,
//! `heapUsed <= heapTotal`. `rss`, `hrtime`, `uptime` and CPU microseconds
//! differ every run on both runtimes, so a recorded value would compare two
//! clocks rather than two implementations.
//!
//! Two divergences are registered, and both are boundaries rather than
//! unfinished work: the account ids (this host has no way to read a group
//! list on macOS without an `unsafe` `libc` call) and the allowed-flag set
//! (the host honours no `NODE_OPTIONS` flag, so claiming one is allowed
//! would promise behaviour that does not happen).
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
            "pi_node_process/{}-{name}-{unique}",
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

/// The probe plus the tool the test drives it through. The probe body is
/// included verbatim, so the fixture and the recording cannot drift.
fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "process_diff",
        label: "node:process differential",
        description: "runs the node:process differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: async (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: await __pi_process_differential(),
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
            source: PathBuf::from(format!("/tmp/pi_node_process/{name}.mjs")),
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

/// The `node:process` rows this host does not match Node on.
///
/// The first rule is a *platform* boundary. `nix` compiles `getgroups` and
/// `getgrouplist` out for Apple targets, and this crate is
/// `#![forbid(unsafe_code)]`, so on macOS the group list is the primary gid
/// alone — a subset of Node's, never a group the caller is not in. On Linux
/// and the BSDs `getgroups(2)` answers and the row matches, so this rule
/// fires only on the machines where the call is actually missing.
///
/// `process.stdin` used to be one of these and is not any more: the host
/// publishes a readable that has **already ended**, which is what a node
/// process with no stdin hands out. The rule's objection — "a Readable that
/// never emits would hang `readline.createInterface({input: process.stdin})`"
/// — does not apply to one that ends, because the interface gets EOF.
///
/// What remains is a *policy* boundary. `allowedNodeEnvironmentFlags` is the
/// set of `NODE_OPTIONS` flags the runtime honours; this host honours none,
/// so the set is empty and `.has("--no-warnings")` is `false` where Node
/// says `true`. Publishing Node's own name list would promise flag
/// behaviour that does not happen, which is the one thing the flag set
/// exists to prevent.
fn accepted_divergence(path: &str) -> Option<&'static str> {
    if path == "/credentials/groupsSorted" {
        return Some(
            "macOS group membership lives in opendirectoryd and nix exposes neither \
             getgroups(2) nor getgrouplist(3) for Apple targets, so the list is the primary \
             gid alone and a one-element list is trivially sorted",
        );
    }
    if path == "/identity/allowedFlagsHasNoWarnings" {
        return Some(
            "the host reads no NODE_OPTIONS flag, so the allowed-flag set is empty rather \
             than Node's name list",
        );
    }
    None
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/process_node.json")).expect("baseline parses")
}

#[test]
fn node_process_matches_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/process_probe.mjs"));
    let got = rt().block_on(probe("process_diff", &source));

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
        "{} unregistered differences from Node: {differences:#?}",
        differences.len()
    );

    // An accepted row has to still *be* a row: if the rule stopped
    // matching, the boundary it documents is gone and the rule is stale.
    for (path, reason) in &accepted {
        assert!(
            accepted_divergence(path).is_some(),
            "accepted divergence {path} no longer matches its rule"
        );
        assert!(!reason.is_empty(), "{path} has no reason");
    }

    // And the set of boundaries is asserted, not reported: a new one means
    // this host stopped promising something, which is a change that should
    // fail here rather than scroll past in a count. Exactly two today —
    // macOS's group list, which `nix` cannot read for Apple targets, and the
    // `NODE_OPTIONS` flag set, which is empty because no flag is honoured.
    // The group-list rule only fires where the call is missing, so Linux
    // sees one.
    let mut boundaries: Vec<&str> = accepted.iter().map(|(_, reason)| *reason).collect();
    boundaries.sort_unstable();
    boundaries.dedup();
    let expected = if cfg!(target_os = "macos") { 2 } else { 1 };
    assert_eq!(
        boundaries.len(),
        expected,
        "expected {expected} registered boundaries, saw: {boundaries:#?}"
    );
}

/// The rules name paths, not a catch-all: a row that is not one of the two
/// boundaries has to fall through to the failure path.
#[test]
fn the_divergence_rules_are_narrow() {
    assert!(accepted_divergence("/identity/pidInteger").is_none());
    assert!(accepted_divergence("/present/version/type").is_none());
    assert!(accepted_divergence("/clocks/hrtimeIsArray").is_none());
    // `process.stdin` is no longer a divergence: the host publishes an
    // already-ended readable, so both of these answer the way node does.
    assert!(accepted_divergence("/present/stdin/type").is_none());
    assert!(accepted_divergence("/standardStreams/stdinIsUndefined").is_none());
    assert!(accepted_divergence("/present/abort/type").is_none());
    assert!(accepted_divergence("/present/umask/type").is_none());
}

/// `process.exit()` cannot exit a daemon, so it refuses by name — but it
/// still has to run the `exit` listeners and set `exitCode` first, because
/// that is the part an extension observes.
#[test]
fn exit_fires_listeners_then_refuses_by_name() {
    let source = r#"
import process from "node:process";
export default function (pi) {
    pi.registerTool({
        name: "exit_probe",
        label: "process.exit probe",
        description: "checks process.exit's refusal shape",
        parameters: { type: "object", properties: {} },
        execute: () => {
            const seen = [];
            process.on("exit", (code) => seen.push(code));
            let thrown = null;
            try {
                process.exit(7);
            } catch (error) {
                thrown = { code: error.code, exitCode: error.exitCode, message: error.message };
            }
            return {
                content: [{ type: "text", text: "ok" }],
                details: { seen, thrown, exitCode: process.exitCode },
            };
        },
    });
}
"#;
    let details = rt().block_on(probe("exit_probe", source));

    assert_eq!(details["seen"], json!([7]));
    assert_eq!(details["thrown"]["code"], json!("ERR_PI_PROCESS_EXIT"));
    assert_eq!(details["thrown"]["exitCode"], json!(7));
    assert_eq!(details["thrown"]["message"], json!("process.exit(7)"));
    assert_eq!(details["exitCode"], json!(7));
}

/// The engine half of `memoryUsage` is a snapshot, so it has to be seeded
/// before any JS runs — not only after the refresher's first wake.
#[test]
fn memory_usage_is_populated_from_the_first_call() {
    let source = r#"
import process from "node:process";
export default function (pi) {
    pi.registerTool({
        name: "memory_probe",
        label: "process.memoryUsage probe",
        description: "checks that the engine snapshot is seeded",
        parameters: { type: "object", properties: {} },
        execute: () => {
            const usage = process.memoryUsage();
            return {
                content: [{ type: "text", text: "ok" }],
                details: {
                    rss: usage.rss > 0,
                    heapTotal: usage.heapTotal > 0,
                    heapUsed: usage.heapUsed > 0,
                    notAboveTotal: usage.heapUsed <= usage.heapTotal,
                },
            };
        },
    });
}
"#;
    let details = rt().block_on(probe("memory_probe", source));

    assert_eq!(details["rss"], json!(true));
    assert_eq!(details["heapTotal"], json!(true));
    assert_eq!(details["heapUsed"], json!(true));
    assert_eq!(details["notAboveTotal"], json!(true));
}
