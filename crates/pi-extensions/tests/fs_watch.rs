//! `fs.watch` — the differential gate and the live delivery test for the
//! `fs` family's last face (plan P6a).
//!
//! # Why the event stream is not in the recording
//!
//! The corpus calls `fs.watch` for real: `pi-subagents`' async result
//! watcher re-reads a results directory whenever a `.json` file appears
//! in it, and `chokidar` builds its whole recursive walk on top of it. So
//! the *delivery* is the feature, not the shape.
//!
//! It is still not recorded, because node and this host sit on the same
//! kernel event source and both coalesce. Measured on node v24.16.0 /
//! macOS: one `writeFileSync` under a live watch produced `rename a.txt`
//! three times, and the watched directory's own basename showed up as a
//! `change` on the next `writeFileSync` — FSEvents batching, not a rule
//! either side implements. A recorded sequence would assert the
//! scheduler. [`a_write_under_a_live_watch_delivers_its_name`] asserts
//! delivery instead: *some* event must arrive, and it must name the file.
//!
//! # What the recording does cover
//!
//! `fixtures/fs_watch_probe.mjs` records node v24.16.0's static surface:
//! `fs.watch`'s own properties, the `FSWatcher` prototype (whose four
//! methods are *enumerable* and whose names are the empty string — a
//! `class` body produces neither), the eleven argument refusals in node's
//! own order, and the eleven option shapes node accepts. `fs.FSWatcher` is
//! `undefined` on node, and the probe records that too: this host must not
//! export it.
//!
//! Two rows are accepted divergences, both about node's private fields
//! (`_handle`, `_ignoreMatcher`, `Symbol(shapeMode)`, `Symbol(kCapture)`)
//! versus this host's `EventEmitter` storage. Own-string and own-symbol
//! key lists on an emitter already differ for every emitter in the host,
//! and no extension can address a private field it does not own.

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
            "pi_fs_watch/{}-{name}-{unique}",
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

/// The live-delivery test needs a per-call deadline well above
/// [`pi_extensions::DEFAULT_TIMEOUT`]'s five seconds.
///
/// The test writes a file and waits for the platform's watcher to say so.
/// That wait is the operating system's coalescing latency, not this
/// host's work, and on a loaded machine — a full `cargo test` run has
/// sixty-odd binaries competing for the same cores — five seconds is
/// occasionally not enough. It failed that way twice in full runs and
/// passed three times out of three in isolation, which is the signature
/// of a load-dependent deadline rather than a defect.
///
/// The assertion that matters is that the *event* arrives, not that it
/// arrives quickly. Thirty seconds still fails loudly on a real
/// regression — a broken pump never delivers at all — while no longer
/// being a coin flip on how busy the machine is.
async fn host_in(cwd: &str) -> JsExtensionHost {
    JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: cwd.to_string(),
            project_trusted: true,
        },
        timeout: Some(std::time::Duration::from_secs(30)),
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
        name: "fs_watch_diff",
        label: "fs.watch differential",
        description: "runs the fs.watch differential probe",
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
            source: PathBuf::from(format!("/tmp/pi_fs_watch/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool("fs_watch_diff", &json!({}).to_string())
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
/// Checked in both directions, like the other gates: a difference that is
/// not here fails the test, and a row here that no longer describes a real
/// difference fails it too.
const ACCEPTED: &[(&str, &str)] = &[
    (
        "/instance/instanceOwnKeys/length",
        "node keeps `_handle` / `_ignoreMatcher` as own fields; this host's EventEmitter stores listeners under different private names — a divergence of the emitter, not of fs.watch",
    ),
    (
        "/instance/instanceSymbols/length",
        "node's `Symbol(shapeMode)` / `Symbol(kCapture)` private slots; this host keeps listener state in plain fields",
    ),
];

fn accepted_divergence(path: &str) -> Option<&'static str> {
    ACCEPTED
        .iter()
        .find(|(accepted, _)| *accepted == path)
        .map(|(_, reason)| *reason)
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/fs_watch_node.json")).expect("baseline parses")
}

#[test]
fn fs_watch_matches_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/fs_watch_probe.mjs"));
    let got = rt().block_on(probe("fs_watch_diff", &source));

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
        "fs.watch diverges from node at {} path(s):\n{}",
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
        "api",
        "instance",
        "closeLifecycle",
        "errors",
        "acceptedOptions",
        "shorthand",
    ] {
        assert!(
            keys.contains_key(required),
            "the recording lost `{required}`"
        );
    }
    assert_eq!(
        expected["instance"]["prototypeKeys"],
        json!(["constructor", "start", "close", "ref", "unref"]),
        "the prototype key list is the shape the gate exists to pin"
    );
    for required in [
        "noArgs",
        "numberPath",
        "optionsNumber",
        "badEncoding",
        "encodingNumber",
        "signalPlain",
        "listenerNotFunction",
        "missingPath",
        "encodingBeforePath",
        "signalBeforePath",
        "pathBeforeListener",
    ] {
        assert!(
            expected["errors"][required].is_object(),
            "the recording lost the `{required}` refusal"
        );
    }
}

// ---------------------------------------------------------------------------
// The live delivery half
//
// The differential probe is static by construction, so it cannot see an
// event at all. This extension drives the real thing: a watcher, a write,
// and the name that has to come back.
// ---------------------------------------------------------------------------

/// Drives four scenarios through the real `node:fs` fragment and reports
/// what it observed.
const LIVE_PROBE: &str = r#"
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

/**
 * The first event whose filename satisfies `wanted`, or `null` on
 * timeout. Every other event is ignored rather than fatal: both node and
 * this host deliver the watched directory's own entry as an extra
 * `change`, and that is FSEvents batching rather than a divergence.
 */
function waitFor(watcher, wanted, timeoutMs) {
  return new Promise((resolve) => {
    const timer = setTimeout(() => {
      watcher.removeListener("change", on);
      resolve(null);
    }, timeoutMs);
    const on = (eventType, filename) => {
      const name = Buffer.isBuffer(filename) ? filename.toString("utf8") : filename;
      if (!wanted(name)) return;
      clearTimeout(timer);
      watcher.removeListener("change", on);
      resolve({ eventType: eventType, name: name, isBuffer: Buffer.isBuffer(filename) });
    };
    watcher.on("change", on);
  });
}

export async function probe() {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "pi-fsw-live-")));

  // 1. A plain watch reports the base name of a direct child.
  const plain = fs.watch(root);
  fs.writeFileSync(path.join(root, "a.json"), "1");
  const direct = await waitFor(plain, (name) => name === "a.json", 5000);
  plain.close();

  // 2. A recursive watch reports the nested path, not the base name.
  const recursive = fs.watch(root, { recursive: true });
  fs.mkdirSync(path.join(root, "sub"));
  fs.writeFileSync(path.join(root, "sub", "b.json"), "2");
  const nested = await waitFor(recursive, (name) => name === "sub/b.json", 5000);
  recursive.close();

  // 3. `encoding: "buffer"` hands the listener a Buffer.
  const buffered = fs.watch(root, { encoding: "buffer" });
  fs.writeFileSync(path.join(root, "c.json"), "3");
  const buffer = await waitFor(buffered, (name) => name === "c.json", 5000);
  buffered.close();

  // 4. A closed watch delivers nothing more.
  const closed = fs.watch(root);
  let afterClose = null;
  closed.on("change", () => {
    afterClose = "event";
  });
  await new Promise((resolve) => {
    closed.once("close", resolve);
    closed.close();
  });
  fs.writeFileSync(path.join(root, "d.json"), "4");
  await new Promise((resolve) => setTimeout(resolve, 250));

  fs.rmSync(root, { recursive: true, force: true });
  return {
    direct: direct,
    nested: nested,
    buffer: buffer,
    afterClose: afterClose,
    hasFsWatcherExport: typeof fs.FSWatcher,
    watchArity: fs.watch.length,
  };
}
"#;

#[test]
fn a_write_under_a_live_watch_delivers_its_name() {
    let scratch = Scratch::new("live");
    let host = rt().block_on(host_in(&scratch.as_str()));
    rt().block_on(async {
        host.load(
            ExtensionEntry {
                source: PathBuf::from("/tmp/pi_fs_watch/live.mjs"),
                id: "live".to_string(),
                label: None,
                package_root: None,
            },
            &probe_source(LIVE_PROBE),
        )
        .await
        .expect("load live extension");
    });

    let outcome = rt()
        .block_on(async {
            tokio::time::timeout(
                Duration::from_secs(30),
                host.execute_tool("fs_watch_diff", &json!({}).to_string()),
            )
            .await
        })
        .expect("the live probe must not hang")
        .expect("execute live probe");
    assert!(!outcome.is_error, "{outcome:?}");
    let details = outcome.details.expect("details");

    // The two event *types* node can report are `change` and `rename`,
    // and which one a write produces is the platform's choice (measured:
    // FSEvents reports `rename` for a fresh file). Both are accepted; a
    // third value would not be.
    for (scenario, expected_name) in [
        ("direct", "a.json"),
        ("nested", "sub/b.json"),
        ("buffer", "c.json"),
    ] {
        let event = &details[scenario];
        assert!(
            !event.is_null(),
            "no `{scenario}` event arrived within 5s: {details}"
        );
        assert_eq!(
            event["name"].as_str(),
            Some(expected_name),
            "`{scenario}` reported the wrong name"
        );
        let kind = event["eventType"].as_str().unwrap_or("");
        assert!(
            kind == "change" || kind == "rename",
            "`{scenario}` reported an event type node cannot produce: {kind}"
        );
    }
    assert_eq!(
        details["buffer"]["isBuffer"],
        json!(true),
        "`encoding: \"buffer\"` must hand the listener a Buffer"
    );
    assert!(
        details["afterClose"].is_null(),
        "a closed watch delivered an event: {details}"
    );
    assert_eq!(
        details["hasFsWatcherExport"].as_str(),
        Some("undefined"),
        "node does not export `fs.FSWatcher` and neither may this host"
    );
    assert_eq!(details["watchArity"], json!(3));
}
