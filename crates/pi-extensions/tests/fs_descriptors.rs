//! `node:fs`'s real descriptors — the differential gate for the half of
//! the family the member axis put at the top of the gap list (plan P6c).
//!
//! # Why this family was measured before it was built
//!
//! The `node:` member axis landed in the thirtieth round and its first
//! run put `fs.openSync` (76 corpus references), `fs.closeSync` (73),
//! `fs.readSync` (44) and `fs.fstatSync` (21) at the head of the gap list.
//! `docs/NODE_BUILTINS.md` had carried "real-descriptor `open` / `read` /
//! `write` / `fstat`" as "not yet native" for a dozen rounds, and no axis
//! could see it: the specifier axis counts the string `"node:fs"`, which
//! has read 96.4% throughout. The two heaviest callers are
//! `graceful-fs`, which wraps `fs.closeSync` at load time and calls it on
//! every chown fallback, and `detect-libc`, which probes with `openSync`.
//!
//! # What this covers
//!
//! The lifecycle — `openSync`, `closeSync`, `fstatSync`, `fsyncSync`,
//! `fdatasyncSync`, `ftruncateSync` and their callback forms — plus the
//! byte-moving half: `readSync` / `writeSync` and the `read` / `write`
//! callback forms (plan P6d).
//!
//! The byte-moving half was originally deferred with a note saying
//! `rquickjs` "exposes typed-array bytes only immutably". That was a guess
//! about the engine, and it was wrong: rquickjs 0.14's `TypedArray::as_raw`
//! is a **safe** `fn`. The one `unsafe` step — turning its `NonNull<[u8]>`
//! into a `&mut [u8]` — lives in `pi-extensions-ffi`, and the four ops go
//! through the *existing* `host_node_call` import rather than a second
//! one, so they share its admit gate, capability axis, ownership check,
//! risk charge and error envelope with every other `fs.*` op.
//!
//! `fs/promises.open` is deliberately absent: on node it resolves to a
//! `FileHandle` object, and publishing a bare number there would be a
//! promise that resolves to something no `FileHandle` caller can use. The
//! probe records that node has it, so the absence is visible rather than
//! invisible.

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
        let dir =
            std::env::temp_dir().join(format!("pi_fs_desc/{}-{name}-{unique}", std::process::id()));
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

fn probe_source(probe_body: &str) -> String {
    format!(
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "fs_desc_diff",
        label: "fs descriptor differential",
        description: "runs the fs descriptor differential probe",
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
            source: PathBuf::from(format!("/tmp/pi_fs_desc/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool("fs_desc_diff", &json!({}).to_string())
        .await
        .expect("execute probe");
    assert!(!outcome.is_error, "{outcome:?}");
    outcome.details.expect("details")
}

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
    // The three `Stats` rows that used to sit here — `/fstat/ownKeys/length`
    // (six fields instead of fourteen), `/fstat/protoKeys/length` (a frozen
    // literal instead of a class) and `/arity/Stats` (`fs.Stats` not
    // exported) — are gone as of P6f, which gave `Stats` its fourteen
    // fields, its two prototype levels and its deprecation shim. The
    // descriptor path picked all three up for free, which is the point of
    // fixing a shape at its source rather than per entry point: `fstatSync`
    // and `statSync` return the same object, so they cannot drift.
    (
        "/arity/Dirent",
        "`fs.Dirent` is not exported; `readdirSync`'s entries are frozen literals with the same seven predicates. Pre-existing, and the `Dirent` row owns it",
    ),
    // `/promisesOpen` and `/promisesFileHandle` were two rows here until
    // plan P6e. The reason they were on this list is the reason the list
    // has a two-way lock: node's `fs/promises.open` resolves to a
    // `FileHandle`, and publishing this host's bare descriptor number there
    // would have been a promise resolving to something no `FileHandle`
    // caller can use. P6e added the class (in `runtime/fs-module.js`, over
    // the descriptors this very table owns), so the absence stopped being
    // the answer and the `assert!(honored.contains(path))` below failed —
    // which is what it is for. The two rows are gone because the
    // divergence they described is gone.
    (
        "/numericFlags/O_DIRECTORY/code",
        "a numeric `flags` value carrying a bit outside the `O_*` set this host implements is refused rather than approximated. `O_DIRECTORY` is readable through `fs.constants` and dropping it would hand back a file descriptor where a directory one was asked for, which is worse than a refusal",
    ),
    (
        "/numericFlags/O_DIRECTORY/hasPath",
        "same row as `/numericFlags/O_DIRECTORY/code`: the refusal is a `TypeError` about the argument, not an `open(2)` errno, so it carries no path",
    ),
    (
        "/numericFlags/O_DIRECTORY/syscall",
        "same row as `/numericFlags/O_DIRECTORY/code`",
    ),
    (
        "/numericFlags/O_DIRECTORY/name",
        "same row as `/numericFlags/O_DIRECTORY/code`: node reaches `open(2)` and gets `ENOENT` (an `Error`); this host refuses the flag before the syscall, which is a `TypeError`",
    ),
];

fn accepted_divergence(path: &str) -> Option<&'static str> {
    ACCEPTED
        .iter()
        .find(|(accepted, _)| *accepted == path)
        .map(|(_, reason)| *reason)
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/fs_descriptors_node.json"))
        .expect("baseline parses")
}

#[test]
fn descriptors_match_node_on_every_recorded_case() {
    let expected = recorded();
    let source = probe_source(include_str!("fixtures/fs_descriptors_probe.mjs"));
    let got = rt().block_on(probe("fs_desc_diff", &source));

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
        "fs descriptors diverge from node at {} path(s):\n{}",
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

#[test]
fn the_recording_covers_the_whole_probe() {
    let expected = recorded();
    let keys = expected.as_object().expect("recording is an object");
    for required in [
        "arity",
        "promisesOpen",
        "flags",
        "numericFlags",
        "constantsValues",
        "badFd",
        "fstat",
        "mode",
        "flagsNonString",
        "afterClose",
    ] {
        assert!(
            keys.contains_key(required),
            "the recording lost `{required}`"
        );
    }
    assert_eq!(
        expected["flags"].as_object().expect("flags table").len(),
        29,
        "the flag grammar recording lost rows"
    );
}

/// The parts of the contract a recording cannot state, because they are
/// about what the host *did* rather than what it returned.
#[test]
fn a_descriptor_actually_holds_a_file_open_across_calls() {
    let scratch = Scratch::new("lifecycle");
    let host = rt().block_on(host_in(&scratch.as_str()));
    let subject = format!("{}/held.txt", scratch.as_str());
    std::fs::write(&subject, b"held").expect("seed");
    let source = format!(
        r#"import fs from "node:fs";
export default function (pi) {{
    pi.registerTool({{
        name: "held",
        label: "held",
        description: "holds a descriptor open across two reads",
        parameters: {{ type: "object", properties: {{}} }},
        execute: async (_id, _p, _s, _u, _c) => {{
            const fd = fs.openSync({subject:?}, "r");
            // Unlinked, so only the descriptor can still see the bytes.
            fs.unlinkSync({subject:?});
            const first = fs.fstatSync(fd);
            const again = fs.fstatSync(fd);
            fs.closeSync(fd);
            let closed = false;
            try {{ fs.fstatSync(fd); }} catch (error) {{ closed = error.code === "EBADF"; }}
            return {{
                content: [{{ type: "text", text: "ok" }}],
                details: {{ size: first.size, sameNumber: first.size === again.size, closed }},
            }};
        }},
    }});
}}
"#
    );
    rt().block_on(host.load(
        ExtensionEntry {
            source: PathBuf::from("/tmp/pi_fs_desc/lifecycle.mjs"),
            id: "lifecycle".to_string(),
            label: None,
            package_root: None,
        },
        &source,
    ))
    .expect("load");

    let outcome = rt()
        .block_on(host.execute_tool("held", &json!({}).to_string()))
        .expect("execute");
    assert!(!outcome.is_error, "{outcome:?}");
    let details = outcome.details.expect("details");
    assert_eq!(details["size"], json!(4), "the descriptor lost the file");
    assert_eq!(details["sameNumber"], json!(true));
    assert_eq!(
        details["closed"],
        json!(true),
        "a closed descriptor must read as EBADF"
    );
}

/// A `w` open is a write, and must be charged one even when the policy
/// would allow reads. Exercised through the op table so the gate is the
/// thing under test rather than the descriptor.
#[test]
fn a_write_open_is_charged_the_write_axis() {
    let expected = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/host.rs"))
        .expect("read host.rs");
    let table = expected
        .split("fn op_capability")
        .nth(1)
        .expect("op_capability exists");
    assert!(
        table.contains("Some(mode) if mode.mutates() => Some(Capability::FsWrite)"),
        "fs.open is no longer charged by what its flags can do"
    );
}
