//! `fs.link` / `fs.truncate` / `fs.fchmod` — and the `cb` rule every
//! `fs` callback entry point shares — against real Node.
//!
//! Plan P6i closed the members that were left on the `std::fs` single-
//! function list after P6f took the symlink family. `linkSync` was the
//! largest of them at 7 corpus references, and it is the only one of the
//! three that needed a new syscall path: `std::fs::hard_link` behind the
//! connector's scope check, where `truncate` and `fchmod` both reuse
//! operations the descriptor table already had.
//!
//! `fixtures/fs_paths2_probe.mjs` runs verbatim here and under node
//! v24.16.0, which recorded `fixtures/fs_paths2_node.json`.
//!
//! The three things this round was most likely to get wrong are all
//! recorded rather than assumed: the by-path `truncate`'s syscall is
//! `open` and not `truncate`, a negative length truncates rather than
//! being refused, and `fs.fchmod`'s `mode` has three distinct error
//! classes for one argument. A fixture that recorded only the happy path
//! would pass an implementation that got all three backwards.
//!
//! **There are two accepted divergences**, listed in `DIVERGENCES` with
//! the reason for each and with the host's own answer asserted in
//! [`the_baseline_covers_the_surface_a_stub_would_miss`]. Neither is a
//! missing member: one is the size of the published surface, which is the
//! point of a port in progress, and the other is a consequence of the
//! connector's atomic write that this round is not entitled to trade away.
//!
//! Running the same comparison over the whole `fs` family is what turned
//! up the third thing, which is neither: the *error message* the whole
//! family reported was this host's own diagnostic text rather than node's.
//! `fs_error` was rebuilding the `io::Error` with `Error::new`, which
//! drops `raw_os_error()`, and passing the connector's `Display` as the
//! message. So every `fs` failure in this host said
//! `ENOENT: host_fs_read: open \`/private/var/...\`: No such file or
//! directory (os error 2), open '<path>'` where node says
//! `ENOENT: no such file or directory, open '<path>'` — a sentence about
//! this host's internals, carrying a canonicalised path the caller never
//! wrote, in the place an extension author looks for their own.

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
            "pi_fs_pathops/{}-{name}-{unique}",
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
        r#"{probe_body}
export default function (pi) {{
    pi.registerTool({{
        name: "fs_pathops_diff",
        label: "fs path ops differential",
        description: "runs the fs.link / fs.truncate / fs.fchmod differential probe",
        parameters: {{ type: "object", properties: {{}} }},
        execute: async (_toolCallId, _params, _signal, _onUpdate, _ctx) => ({{
            content: [{{ type: "text", text: "ok" }}],
            details: await probe(),
        }}),
    }});
}}
"#,
        probe_body = include_str!("fixtures/fs_paths2_probe.mjs")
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
            source: PathBuf::from("/tmp/pi_fs_pathops/diff.mjs"),
            id: "fs_pathops_diff".to_string(),
            label: None,
            package_root: None,
        },
        &probe_source(),
    )
    .await
    .expect("load the probe extension");

    let outcome = host
        .execute_tool("fs_pathops_diff", &json!({}).to_string())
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

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/fs_paths2_node.json"))
        .expect("the recorded Node baseline parses")
}

/// The leaves this host answers differently from node, each with the
/// reason and with an assertion of the host's own answer somewhere below.
///
/// A list rather than a tolerance: a differential that quietly skips a
/// path is a differential that cannot fail, and the next round's
/// divergence lands in the same gap unnoticed.
#[cfg(target_os = "linux")]
const PLATFORM_DIVERGENCES: &[(&str, &str)] = &[
    (
        "/truncate/hugeLength/ok",
        "the recording ran on macOS/APFS, where truncating to MAX_SAFE_INTEGER creates a sparse file. Linux filesystems bound file size, so the same ftruncate fails with EFBIG; the host reports the OS error instead of pretending the file grew",
    ),
    (
        "/truncate/hugeLength/value",
        "same platform boundary as `/truncate/hugeLength/ok`: macOS returns the sparse size, Linux returns the OS error",
    ),
    (
        "/truncate/hugeLength/name",
        "same platform boundary as `/truncate/hugeLength/ok`",
    ),
    (
        "/truncate/hugeLength/code",
        "same platform boundary as `/truncate/hugeLength/ok`: the Linux kernel returns EFBIG",
    ),
    (
        "/truncate/hugeLength/syscall",
        "same platform boundary as `/truncate/hugeLength/ok`: the failing call is ftruncate, which node also names",
    ),
    (
        "/truncate/hugeLength/path",
        "same platform boundary as `/truncate/hugeLength/ok`: node's ftruncate failure carries no path, and neither does the host's",
    ),
    (
        "/truncate/hugeLength/message",
        "same platform boundary as `/truncate/hugeLength/ok`: the host reports the Linux OS error text",
    ),
];

#[cfg(not(target_os = "linux"))]
const PLATFORM_DIVERGENCES: &[(&str, &str)] = &[];

const DIVERGENCES: &[(&str, &str)] = &[
    (
        "/statics/publishedCount",
        "this host publishes 75 of node's 105 names. A subset is the point \
         of the port, not a defect; the count is pinned so it cannot drift \
         silently, and the frontier that would close it is in the plan.",
    ),
    (
        "/link/sameFile",
        "`writeFileSync` goes through the connector's temp-file-then-rename, \
         so it installs a new inode and severs any hard link to the path. \
         Node truncates in place and the two names keep sharing. The \
         atomic write is deliberate -- it is why a failed write leaves the \
         previous contents in place -- and changing it to chase this \
         would trade a crash-safety property for a link-count one.",
    ),
];

/// Both sides with the diverging leaves removed, so `collect_differences`
/// sees only what is supposed to match.
///
/// A divergence's leaf does not have to exist on both sides — the node
/// recording of a failed call carries only the keys node itself sets, and
/// the host's answer to the same call carries the ones it sets — so a
/// missing segment means *this* divergence has nothing to remove here, not
/// that the whole pass has to be abandoned. Abandoning it was a real bug:
/// the first divergence whose leaf the recording happens not to carry
/// stopped every divergence after it from being applied, and the ones that
/// were never applied then showed up as differences between the two sides.
fn without_divergences(value: &Value) -> Value {
    let mut value = value.clone();
    'divergence: for (path, _) in DIVERGENCES.iter().chain(PLATFORM_DIVERGENCES) {
        let mut cursor = &mut value;
        for segment in path.split('/').skip(1) {
            match cursor
                .as_object_mut()
                .and_then(|object| object.get_mut(segment))
            {
                Some(next) => cursor = next,
                None => continue 'divergence,
            }
        }
        let parent_path = path.rsplit_once('/').map(|(head, _)| head).unwrap_or("");
        let key = path.rsplit('/').next().unwrap_or(path);
        let mut cursor = &mut value;
        for segment in parent_path.split('/').skip(1) {
            match cursor
                .as_object_mut()
                .and_then(|object| object.get_mut(segment))
            {
                Some(next) => cursor = next,
                None => continue 'divergence,
            }
        }
        if let Some(object) = cursor.as_object_mut() {
            object.remove(key);
        }
    }
    value
}

#[test]
fn the_three_path_ops_and_the_callback_rule_match_node() {
    let expected = without_divergences(&recorded());
    let got = without_divergences(&rt().block_on(probe()));

    let mut all = Vec::new();
    collect_differences(&expected, &got, "", &mut all);
    assert!(
        all.is_empty(),
        "fs.link / fs.truncate / fs.fchmod diverge from Node at {} path(s):\n{}",
        all.len(),
        all.iter()
            .take(40)
            .map(|(path, want, got)| format!("  {path}\n    node: {want}\n    host: {got}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// A differential against a fixture that recorded nothing would pass for a
/// stub. These counts are the guard on the guard, and each one is a
/// specific way this host could be wrong in a way the comparison would
/// not otherwise see.
#[test]
fn the_baseline_covers_the_surface_a_stub_would_miss() {
    let expected = recorded();

    // The two registered divergences, asserted rather than assumed. A
    // divergence nobody checks is a divergence that grows: this host's
    // answer is written down here so a change to either side is a failing
    // test rather than a new row in a doc nobody diffs.
    // 79 as of the round that added the polling pair (`watchFile` /
    // `unwatchFile`) to the 77 of plan P6j. The number is
    // this host's own published count, and it moves whenever a name is
    // bridged — which is the point: a bare `>` against node's count would
    // stop noticing the moment this host's own list changed shape.
    // left. Node publishes 105.
    assert!(
        expected["statics"]["publishedCount"].as_u64().unwrap_or(0) > 79,
        "node's published count should exceed this host's 79"
    );
    let got = rt().block_on(probe());
    assert_eq!(
        got["statics"]["publishedCount"].as_u64(),
        Some(79),
        "this host's own published count moved; update the divergence note"
    );
    assert_eq!(
        got["link"]["sameFile"]["value"],
        json!("shared"),
        "the atomic write is what severs the link; if this changed, the \
         divergence above is wrong"
    );

    // Arity, and the two numbers a host would get wrong by deriving them:
    // `fsp.truncate.length` is **1** while `fs.truncate.length` is 3, and
    // `fs.fspTruncate` being 1 is node's own count of a function whose
    // second parameter is optional.
    assert_eq!(
        expected["statics"]["arity"],
        json!({
            "linkSync": 2, "link": 3, "fspLink": 2,
            "truncateSync": 2, "truncate": 3, "fspTruncate": 1,
            "fchmodSync": 2, "fchmod": 3,
        })
    );

    // The shape fact the whole `fchmod` decision rests on: `fs/promises`
    // publishes **no** `fchmod`. A host that added one would hand an
    // extension a promise-shaped name node does not have, and the
    // extension could come to depend on it.
    assert_eq!(expected["statics"]["fspFchmodType"], json!("undefined"));
    assert_eq!(expected["statics"]["fspFchmodInPromises"], json!(false));
    assert_eq!(expected["statics"]["fsFchmodType"], json!("function"));

    // Twenty-seven callback entry points, each of which must **throw**
    // without a callback. The count is the guard against a future edit
    // adding a form and forgetting the rule: this round added three
    // (`link`, `truncate`, `fchmod`) and all three are in the corpus.
    let forms = expected["callbackRequired"]
        .as_object()
        .expect("callbackRequired is an object");
    assert_eq!(forms.len(), 27, "the cb-rule corpus shrank or grew");
    for name in ["link", "truncate", "fchmod"] {
        assert!(
            forms.contains_key(name),
            "the cb-rule corpus is missing `{name}`"
        );
    }
    for (name, case) in forms {
        assert_eq!(
            case["ok"],
            json!(false),
            "`fs.{name}` must refuse a missing cb"
        );
        assert_eq!(
            case["code"],
            json!("ERR_INVALID_ARG_TYPE"),
            "`fs.{name}` must answer a missing cb with ERR_INVALID_ARG_TYPE"
        );
        assert!(
            case["message"]
                .as_str()
                .unwrap_or_default()
                .contains("\"cb\" argument must be of type function"),
            "`fs.{name}` must name `cb`, got {:?}",
            case["message"]
        );
    }
}

/// The behaviours that are easiest to get backwards, each recorded.
#[test]
fn the_recorded_baseline_pins_what_a_naive_port_gets_wrong() {
    let expected = recorded();

    // --- `link` is a hard link, and its error names the **source** ------
    let link = &expected["link"];
    assert_eq!(link["sameInode"]["value"], json!("true"));
    assert_eq!(link["sameFile"]["value"], json!("rewritten"));
    // The destination existing is `EEXIST` and `err.path` is the
    // *source* — the one surprising thing about this syscall, and the
    // reason the host decodes its two arguments by name.
    assert_eq!(link["existing"]["code"], json!("EEXIST"));
    assert_eq!(link["existing"]["path"], json!("<S>/src.txt"));
    assert_eq!(link["missingSource"]["code"], json!("ENOENT"));
    assert_eq!(link["missingSource"]["path"], json!("<S>/nope"));
    // The two argument names are node's and are not interchangeable.
    assert!(link["badExistingType"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("\"existingPath\""));
    assert!(link["badNewType"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("\"newPath\""));

    // --- `truncate`'s syscall is `open`, and `-1` truncates ------------
    let truncate = &expected["truncate"];
    assert_eq!(truncate["missing"]["syscall"], json!("open"));
    assert_eq!(truncate["onDirectory"]["code"], json!("EISDIR"));
    assert_eq!(truncate["onDirectory"]["syscall"], json!("open"));
    // A negative length is not refused. A `len < 0 → throw` fold would
    // answer `ERR_OUT_OF_RANGE` where node answers "size 0".
    assert_eq!(truncate["negative"]["value"], json!("0"));
    assert_eq!(truncate["undefinedExplicit"]["value"], json!("0"));
    // And `null` is **not** the same as `undefined` — the one place this
    // argument is three-valued, which is why it cannot be a `len == null`
    // fold.
    assert_eq!(
        truncate["nullLength"]["code"],
        json!("ERR_INVALID_ARG_TYPE")
    );
    assert_eq!(truncate["nanLength"]["code"], json!("ERR_OUT_OF_RANGE"));
    assert_eq!(
        truncate["fractionalLength"]["code"],
        json!("ERR_OUT_OF_RANGE")
    );
    assert_eq!(
        truncate["stringLength"]["code"],
        json!("ERR_INVALID_ARG_TYPE")
    );
    // Growing is legal, and to an arbitrary length.
    assert_eq!(truncate["grow"]["value"], json!("20"));
    assert_eq!(truncate["beyondEnd"]["value"], json!("99"));
    assert_eq!(truncate["returnsUndefined"]["value"], json!("<undefined>"));
    // The two descriptor refusals keep their own syscalls.
    assert_eq!(truncate["readOnlyFd"]["syscall"], json!("ftruncate"));
    assert_eq!(truncate["unissuedFd"]["code"], json!("EBADF"));

    // --- `fchmod`'s `mode` has three error classes ---------------------
    let fchmod = &expected["fchmod"];
    // setuid / setgid / sticky are ordinary permission bits here, which
    // is why the connector masks `0o7777` rather than `0o777`.
    assert_eq!(fchmod["setuid"]["value"], json!("4755"));
    assert_eq!(fchmod["setgid"]["value"], json!("2755"));
    assert_eq!(fchmod["sticky"]["value"], json!("1777"));
    // A string is an **octal** literal; one with a non-octal digit is a
    // third error class, not a `NaN`.
    assert_eq!(fchmod["stringMode"]["value"], json!("700"));
    assert_eq!(
        fchmod["decimalStringMode"]["code"],
        json!("ERR_INVALID_ARG_VALUE")
    );
    // Above the mask the kernel masks rather than refuses.
    assert_eq!(fchmod["aboveMask"]["value"], json!("0"));
    // Two different `ERR_OUT_OF_RANGE` reasons for one argument.
    assert_eq!(fchmod["negative"]["code"], json!("ERR_OUT_OF_RANGE"));
    assert!(fchmod["negative"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains(">= 0 && <= 4294967295"));
    assert!(fchmod["nanMode"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("It must be an integer"));
    // `null` is described as **undefined** — node coalesces the two, and a
    // host that passed `null` through would print "Received null".
    assert!(fchmod["nullMode"]["message"]
        .as_str()
        .unwrap_or_default()
        .ends_with("Received undefined"));
    // `fchmod` needs no write permission: it works on a read-only
    // descriptor, which a port that routed it through a writable open
    // would refuse.
    assert_eq!(fchmod["readOnlyFd"]["ok"], json!(true));
    assert_eq!(fchmod["onDirectoryFd"]["value"], json!("700"));
    assert_eq!(fchmod["closedFd"]["code"], json!("EBADF"));
    assert_eq!(fchmod["closedFd"]["syscall"], json!("fchmod"));
    // The same syscall, promise-shaped, through the class — which is the
    // only way to reach it through `node:fs/promises`.
    assert_eq!(fchmod["viaFileHandle"]["value"], json!("604"));
}

/// The scope check is the property the connector exists for, and a
/// differential run inside one scratch directory cannot see it.
#[test]
fn a_link_cannot_reach_out_of_the_configured_scope() {
    let outside = Scratch::new("outside");
    let inside = Scratch::new("inside");
    std::fs::write(outside.0.join("secret.txt"), "not yours").expect("seed the outside file");

    let script = r#"
export default function (pi) {
    pi.registerTool({
        name: "scope_link",
        label: "scope link",
        description: "tries to link a file outside the scope",
        parameters: { type: "object", properties: {} },
        execute: async () => {
            const fs = globalThis.__pi_virtual_modules["node:fs"];
            let refused = null;
            let made = null;
            try {
                fs.linkSync(__OUTSIDE__ + "/secret.txt", __INSIDE__ + "/stolen.txt");
                made = "created";
            } catch (e) {
                refused = { code: e.code, syscall: e.syscall ?? null };
            }
            return { content: [{ type: "text", text: "ok" }], details: { refused, made } };
        },
    });
}
"#
    .replace("__OUTSIDE__", &format!("{:?}", outside.as_str()))
    .replace("__INSIDE__", &format!("{:?}", inside.as_str()));

    // The scope is the thing under test, so the connector is the enforcing
    // one: a single root that is the *destination* directory, and a
    // permissive symlink policy so the refusal below can only be about the
    // source path. `follow_symlinks: true` also removes the `/tmp` ->
    // `/private/tmp` rewrite that would otherwise make the root comparison a
    // coin flip on macOS.
    let root = std::fs::canonicalize(&inside.0).expect("canonicalize the inside dir");
    let host = rt().block_on(async {
        JsExtensionHost::with_options(HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: inside.as_str(),
                project_trusted: true,
            },
            fs: Some(pi_extensions::FsConnector::new(
                pi_extensions::FsConnectorConfig {
                    scope: pi_extensions::CapabilityScope {
                        roots: vec![root],
                        follow_symlinks: true,
                        max_write_bytes: None,
                    },
                    global_max_write_bytes: 16 * 1024 * 1024,
                    enforce_roots: true,
                },
            )),
            ..HostOptions::default()
        })
        .await
        .expect("build the host")
    });

    rt().block_on(async {
        host.load(
            ExtensionEntry {
                source: PathBuf::from("/tmp/pi_fs_pathops/scope.mjs"),
                id: "scope_link".to_string(),
                label: None,
                package_root: None,
            },
            &script,
        )
        .await
        .expect("load the scope probe");

        let outcome = host
            .execute_tool("scope_link", &json!({}).to_string())
            .await
            .expect("execute the scope probe");
        assert!(!outcome.is_error, "{outcome:?}");
        let details = outcome.details.expect("details");

        // A hard link is the sharpest of the link family for this test:
        // it does not copy the bytes, it makes a second name for the same
        // inode, so a host that checked only the *destination* would hand
        // the extension a live handle on a file it was never granted.
        assert_eq!(
            details["made"],
            Value::Null,
            "the link must not have been created"
        );
        assert_eq!(details["refused"]["code"], json!("EACCES"));
        assert!(
            !inside.0.join("stolen.txt").exists(),
            "a refused link must leave nothing behind"
        );
    });
}
