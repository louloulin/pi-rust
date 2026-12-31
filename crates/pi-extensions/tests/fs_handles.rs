//! `fs.FileHandle` and `fs.Dir` differential against real Node.
//!
//! Plan P6e answered the one member the member axis put at the top of its
//! list for twenty-five rounds: `fs/promises.open`. It is a *single member*
//! name, and it is cited twenty-one times by one corpus extension —
//! `pi-web-access`, which reads a file through `open` / `stat` / `readFile`
//! / `close` and walks a directory through `opendir` plus `for await`. Both
//! halves were unimplemented, and the reason they were is the interesting
//! part: `fs/promises.open` on node resolves to a **`FileHandle` object**,
//! not to a descriptor number, so a `promisify(openSync)` would have been a
//! promise resolving to something every `FileHandle` caller cannot use. The
//! honest answer was a class, and a class needs somewhere to live.
//!
//! It lives in `runtime/fs-module.js`, beside the two stream classes, for
//! the reason those are there: `rquickjs` 0.14 registering a Rust class
//! requires the `unsafe impl JsLifetime` that `JsClass` demands, and this
//! crate is `#![forbid(unsafe_code)]`. What the class *wraps* did not have
//! that excuse — a `std::fs::File` and a `std::fs::ReadDir` are kernel
//! resources, and they are in Rust (`src/fs_descriptors.rs` and the new
//! `src/fs_dir.rs`). So the shape is JavaScript and the resource is not,
//! which is the same split the rest of the `node:fs` family draws.
//!
//! `fixtures/fs_handles_probe.mjs` runs verbatim here and under node
//! v24.16.0, which recorded `fixtures/fs_handles_node.json`.
//!
//! **There are two accepted divergences**, and they are
//! `is_accepted_divergence` below rather than prose, for the reason
//! `node_string_decoder.rs` has one: a list that only ever grows is not a
//! differential. The predicate names two exact paths and the test asserts
//! they *still occur* — so a fix that made the host match node would fail
//! until the predicate was deleted, which is the moment someone has to
//! decide whether the reason it was written down still holds. Both are
//! structural (a bit `OpenOptions` cannot carry, and a V8-vs-QuickJS error
//! string) rather than work left undone.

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
            "pi_fs_handles/{}-{name}-{unique}",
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

fn probe_source() -> String {
    format!(
        r#"{}
export default function (pi) {{
    pi.registerTool({{
        name: "fs_handles_diff",
        label: "fs handles differential",
        description: "runs the fs.FileHandle / fs.Dir differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: async (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: await __pi_fs_handles_differential(),
        }}),
    }});
}}
"#,
        include_str!("fixtures/fs_handles_probe.mjs")
    )
}

async fn probe() -> Value {
    let scratch = Scratch::new("diff");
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
    .expect("build the host");

    host.load(
        ExtensionEntry {
            source: PathBuf::from("/tmp/pi_fs_handles/diff.mjs"),
            id: "fs_handles_diff".to_string(),
            label: None,
            package_root: None,
        },
        &probe_source(),
    )
    .await
    .expect("load the probe extension");

    let outcome = host
        .execute_tool("fs_handles_diff", &json!({}).to_string())
        .await
        .expect("execute the probe");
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

/// The two paths this host is allowed to disagree on.
///
/// Both are structural rather than incidental: neither is something a
/// better implementation of this feature would fix, and each is here
/// because the alternative is a fixture that says nothing. The two-way
/// lock in the test above is what keeps them from becoming a list that
/// only grows — if either stops being a divergence, that is a failure
/// until the predicate is deleted and the reason re-examined.
fn is_accepted_divergence(raw: &str) -> bool {
    // `collect_differences` builds its paths from an empty root, so they
    // all carry a leading separator. Normalised here rather than in the
    // collector because the collector's paths are also what the failure
    // message prints, and `/fileHandle/fsync/message` is the more useful
    // thing to read.
    let path = raw.strip_prefix('/').unwrap_or(raw);
    match path {
        // **A numeric `flags` value carrying a bit this host cannot
        // express.** The probe passes `1 << 30` — `0x40000000`, a bit
        // `fs.constants` does not even publish on this platform — and node
        // hands the whole number to `uv_fs_open`, which passes it to
        // `open(2)`, which refuses it with `EACCES` because the access mode
        // it encodes is not one the caller may use. This host has no way to
        // do that: `std::fs::OpenOptions` cannot carry an arbitrary `O_*`
        // bitmask, and forwarding one would need `libc::open`, which needs
        // an `unsafe` block in a crate that is `#![forbid(unsafe_code)]`. So
        // `parse_flags_number` refuses a bit it does not model, and the
        // refusal is `ERR_INVALID_ARG_VALUE`.
        //
        // That is a *deliberate* posture rather than a shortfall — the flag
        // table's own documentation says a bit that is not honoured is
        // refused rather than quietly dropped, because a caller that asked
        // for a directory descriptor and got a file descriptor is worse off
        // than one that was told no.
        "fileHandle/argumentErrors/badFlagsNumber" => true,
        // **The message for calling a method `FileHandle` does not have.**
        // `fh.fsync()` is `TypeError: handle.fsync is not a function` on
        // node, and `TypeError: not a function` here — the text comes from
        // V8, and it names the receiver and the property while QuickJS says
        // neither. The *class* is right either way, which is what this probe
        // case is really for: node's `FileHandle` has `datasync` and **no**
        // `fsync`, which is a common misremembering, and a host that added
        // an `fsync` would pass this case while being wrong about the
        // surface. The fix is not to add the method — that would make
        // `typeof fh.fsync === "function"` true where node's is false, which
        // is a *larger* divergence — but to keep the absence and accept the
        // engine's wording for it.
        "fileHandle/fsync/message" => true,
        _ => false,
    }
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/fs_handles_node.json"))
        .expect("the recorded Node baseline parses")
}

#[test]
fn the_file_handle_and_dir_classes_match_node_on_every_recorded_case() {
    let expected = recorded();
    let got = rt().block_on(probe());

    let mut all = Vec::new();
    collect_differences(&expected, &got, "", &mut all);
    // Two-way lock, for the reason in the module docs: if the divergence
    // stops being one, that is a failure too, because the reason it was
    // written down no longer holds.
    let (accepted, differences): (Vec<_>, Vec<_>) = all
        .into_iter()
        .partition(|(path, _, _)| is_accepted_divergence(path));

    // The real divergences first, because they are the ones worth reading.
    assert!(
        differences.is_empty(),
        "the fs.FileHandle / fs.Dir classes diverge from Node at {} path(s):\n{}",
        differences.len(),
        differences
            .iter()
            .take(40)
            .map(|(path, want, got)| format!("  {path}\n    node: {want}\n    host: {got}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert_eq!(
        accepted.len(),
        2,
        "the two documented divergences no longer occur exactly once each; re-measure Node \
         and either narrow `is_accepted_divergence` or drop the entry"
    );
}

/// A differential against a fixture that recorded nothing would pass for a
/// stub. These counts are the guard on the guard — and each one is a
/// specific way this host could be wrong in a way the comparison would not
/// otherwise see.
#[test]
fn the_baseline_covers_the_surface_a_stub_would_miss() {
    let expected = recorded();

    // The class surface. `FileHandle` must not be on `node:fs` — node
    // publishes no such name — and `Dir` must be, or `d instanceof fs.Dir`
    // is false for a reason no method call would reveal.
    assert_eq!(expected["statics"]["fsFileHandleIsUndefined"], json!(true));
    assert_eq!(expected["statics"]["fsDirIsFunction"], json!(true));
    assert_eq!(expected["statics"]["handleCtorName"], json!("FileHandle"));
    assert_eq!(expected["statics"]["dirCtorName"], json!("Dir"));
    assert_eq!(expected["statics"]["handleIsEventEmitter"], json!(true));
    assert_eq!(expected["statics"]["dirIsEventEmitter"], json!(false));
    assert_eq!(expected["statics"]["dirPathIsAccessor"], json!(true));
    assert_eq!(expected["statics"]["handleHasAsyncDispose"], json!(true));
    assert_eq!(expected["statics"]["dirHasAsyncDispose"], json!(true));

    // Eighteen implemented `FileHandle` members and seven `Dir` ones. A
    // count rather than a list, because the list is what the comparison
    // already checks; the count is here so that a member *removed* from the
    // fixture and from the host together cannot pass.
    assert_eq!(
        expected["statics"]["handleProtoMembers"]
            .as_array()
            .unwrap()
            .len(),
        18
    );
    assert_eq!(
        expected["statics"]["dirProtoMembers"]
            .as_array()
            .unwrap()
            .len(),
        7
    );

    // The declared gaps, recorded rather than only filtered — the fixture
    // names what is missing so that publishing one of these is a change
    // that has to show up here.
    assert_eq!(
        expected["statics"]["handleProtoGaps"],
        json!(["getAsyncId", "readableWebStream", "sync"])
    );
    assert_eq!(
        expected["statics"]["dirProtoGaps"],
        json!(["processReadResult", "readSyncRecursive"])
    );

    // Node's own property names. This is the constraint that made the
    // implementation put the descriptor in a `WeakMap`: an implementation
    // that stored `this.fd` would have five own names and fail here, which
    // is the point of recording them.
    assert_eq!(
        expected["statics"]["handleOwnNames"],
        json!(["_events", "_eventsCount", "_maxListeners", "close"])
    );
    assert_eq!(expected["statics"]["dirOwnNames"], json!([]));
    assert_eq!(expected["statics"]["dirOwnSymbols"], json!([]));
}

/// The failure branches, which are the half a differential usually drops.
#[test]
fn the_recorded_baseline_still_refuses_what_node_refuses() {
    let expected = recorded();

    // A handle that has been closed reports `EBADF` naming the syscall, and
    // the *message* is `file closed` — not the `bad file descriptor` the
    // host raises for a number it never issued. That difference is the
    // reason the closed flag is JavaScript rather than Rust: node makes the
    // distinction on its side of the bridge, so it has to be made here too.
    let use_after_close = &expected["fileHandle"]["useAfterClose"];
    assert_eq!(use_after_close["ok"], json!(false));
    assert_eq!(use_after_close["code"], json!("EBADF"));
    assert_eq!(use_after_close["syscall"], json!("fstat"));
    assert_eq!(use_after_close["message"], json!("file closed"));
    // And `fd` is `-1` rather than a throw: it is documented as a check.
    assert_eq!(expected["fileHandle"]["fdAfterClose"]["value"], json!(-1));
    // `FileHandle.close()` is idempotent. `Dir.close()` is not, and the
    // asymmetry is node's own; an implementation that made them agree
    // would fail exactly one of these two.
    assert_eq!(expected["fileHandle"]["doubleClose"]["ok"], json!(true));
    assert_eq!(
        expected["dir"]["doubleClose"]["code"],
        json!("ERR_DIR_CLOSED")
    );
    assert_eq!(
        expected["dir"]["doubleClose"]["message"],
        json!("Directory handle was closed")
    );
    // `path` survives a close on both sides; only the reads do not.
    assert_eq!(expected["dir"]["pathAfterClose"]["ok"], json!(true));

    // A positioned write to a read-only handle is `EBADF` naming `write` —
    // the syscall is the C function, not the JavaScript method, so
    // `fs.writeSync` and `FileHandle.write` both say `write`.
    let read_only = &expected["fileHandle"]["writeToReadOnly"];
    assert_eq!(read_only["code"], json!("EBADF"));
    assert_eq!(read_only["syscall"], json!("write"));
    assert_eq!(
        read_only["message"],
        json!("EBADF: bad file descriptor, write")
    );

    // The three argument refusals the host can reproduce, and the one it
    // cannot (the accepted divergence).
    let errors = expected["fileHandle"]["argumentErrors"]
        .as_object()
        .expect("argumentErrors is an object");
    assert_eq!(errors["badPath"], json!("ERR_INVALID_ARG_TYPE"));
    assert_eq!(errors["missingPath"], json!("ERR_INVALID_ARG_TYPE"));
    assert_eq!(errors["badFlags"], json!("ERR_INVALID_ARG_VALUE"));
    assert_eq!(errors["badFlagsNumber"], json!("EACCES"));

    // `opendir` on a file and on a gap are `ENOTDIR` and `ENOENT`, and the
    // errno names are what a scope check and a `read_dir` disagree about:
    // a connector refusal reuses `fs_error` and names the path, an errno
    // from the open does not.
    assert_eq!(expected["dir"]["opendirNotADirectory"], json!("ENOTDIR"));
    assert_eq!(expected["dir"]["opendirMissing"], json!("ENOENT"));
}

/// The two properties that are easiest to get wrong and easiest to hide.
#[test]
fn the_baseline_pins_cursor_semantics_and_the_iteration_close() {
    let expected = recorded();

    // `readFile` reads from the **cursor**, not from the path. A port that
    // re-read the file by path would return "hello world" here, where node
    // returns an empty buffer because `readFile("utf-8")` already consumed
    // the eleven bytes.
    assert_eq!(expected["fileHandle"]["readFileText"], json!("hello world"));
    assert_eq!(expected["fileHandle"]["readFileLength"], json!(0));
    assert_eq!(
        expected["fileHandle"]["readAfterReadFile"]["value"]["bytesRead"],
        json!(0)
    );
    // A *positioned* read does not move the cursor, which is what makes
    // `writeAndReadBack` end with the whole six bytes rather than none.
    assert_eq!(
        expected["fileHandle"]["writeAndReadBack"],
        json!({ "bytesRead": 6, "text": "abcdef" })
    );

    // `for await` **closes the handle**, and that is the observable
    // difference between iterating a `Dir` and looping on `Dir.read()`: the
    // explicit loop leaves the handle open (the probe's `readShape` case
    // walks to the end and then closes it itself), while the iterator's
    // exhaustion is what closed it, so the `read` after it is a refusal.
    assert_eq!(expected["dir"]["iterate"]["ok"], json!(false));
    assert_eq!(expected["dir"]["iterate"]["code"], json!("ERR_DIR_CLOSED"));
    // And it is `read`-shaped rather than `readSync`-shaped: both refuse
    // after a close, so a host that only guarded one of them would pass
    // neither of these if it guarded the wrong one.
    assert_eq!(
        expected["dir"]["readSyncAfterClose"]["code"],
        json!("ERR_DIR_CLOSED")
    );
    assert_eq!(
        expected["dir"]["iterateAfterClose"]["code"],
        json!("ERR_DIR_CLOSED")
    );

    // `Dirent`s carry `parentPath` and no `path` — Node 20 renamed the
    // field and left no alias — and the two entry points that build one
    // agree, which is the property the shared Rust `Dirent` type exists for.
    let entries = expected["dirent"]["entries"]
        .as_array()
        .expect("entries is an array");
    assert!(
        entries.len() >= 7,
        "the listing corpus shrank: {}",
        entries.len()
    );
    for entry in entries {
        assert_eq!(
            entry["hasPath"],
            json!(false),
            "`Dirent.path` is gone on node"
        );
        assert!(
            entry["parentPath"].is_string(),
            "`parentPath` is the field that is there"
        );
    }
    assert_eq!(
        expected["dirent"]["readdirWithFileTypesMatches"]["same"],
        json!(true),
        "`opendir` and `readdirSync(withFileTypes)` must report the same predicates"
    );
    // And the symlink is a symlink: a `readdir` that followed it would
    // report a plain file and the cross-check above would still pass.
    let link = entries
        .iter()
        .find(|entry| entry["name"] == json!("link.txt"))
        .expect("the symlink is listed");
    assert_eq!(link["isSymbolicLink"], json!(true));
    assert_eq!(link["isFile"], json!(false));
}
