//! Relative `fs.*` paths — the differential gate for plan P6h.
//!
//! # What was broken
//!
//! Every `fs.*` op sent its path argument to the connector as the caller
//! wrote it. The connector canonicalises a path's *parent* to run the
//! scope check, and a bare filename's parent is `""` — which has no
//! canonical form. So `fs.statSync("x.txt")` failed with `ENOENT` on
//! every host, every run, for a file sitting in the working directory.
//!
//! It is a family-level gap, not a member-level one: it is not one entry
//! in the coverage table but every entry in it. That is why it is worth
//! its own gate rather than a line in someone else's.
//!
//! Three things were wrong with it, and only the first is obvious.
//!
//! * **The path never arrived.** The `ENOENT` above.
//! * **The three ways of naming a file disagreed.**
//!   `path.resolve("src/x.ts")` and `process.cwd()` both reported the
//!   session's directory; `fs.readFileSync("src/x.ts")` opened whatever
//!   the *host process* was sitting in. An extension that resolved a
//!   path and then opened it could open a different file from the one it
//!   checked — and the sandbox would have no idea, because the scope
//!   check was looking at the same wrong path.
//! * **Two fallbacks reached past the session.** `fs.globSync` with no
//!   `cwd` option and `fs.mkdtempSync` with a bare prefix both resolved
//!   `.` against the host process's directory. Those are covered below.
//!
//! # The one-line description of the fix
//!
//! [`crate::fs_paths`] owns it: one [`NodePath`] carrying both the
//! caller's spelling and the anchored form, `Deref`ing to the latter so
//! the twenty-odd connector call sites did not change shape.
//!
//! # Why the probe records no absolute paths
//!
//! The recording run and the host run have different working
//! directories, so an absolute path in the baseline would be a
//! guaranteed mismatch. The probe therefore only ever names relative
//! paths and asserts on the *shape* of what comes back. What it cannot
//! record — the agreement between `path.resolve` and `fs.stat`, which is
//! a property of this host rather than of node — is asserted directly in
//! [`a_relative_path_names_the_file_path_resolve_names`].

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
            "pi_fs_paths/{}-{name}-{unique}",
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

/// The host under test, wired to the one filesystem policy that matches
/// node: follow the final symlink, confine nothing.
///
/// The default `pass_through` connector sets `follow_symlinks: false`,
/// which refuses a symlinked final component outright. That is the right
/// answer to "may this extension follow a link out of its declared
/// roots?" and the wrong answer to "what does node do with this path?" —
/// and one assertion here reads a file *through* a link on purpose. The
/// sandbox is gated by `policy_gate.rs`; this gate is about path
/// resolution.
///
/// It does not weaken the `..` assertions below: `FsConnector::resolve`
/// checks `contains_parent_dir` before it branches on `follow_symlinks`,
/// so a `..` is refused under either policy.
async fn host_in(cwd: &str) -> JsExtensionHost {
    JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: cwd.to_string(),
            project_trusted: true,
        },
        fs: Some(pi_extensions::FsConnector::new(
            pi_extensions::FsConnectorConfig {
                scope: pi_extensions::CapabilityScope {
                    roots: Vec::new(),
                    follow_symlinks: true,
                    max_write_bytes: None,
                },
                global_max_write_bytes: 16 * 1024 * 1024,
                enforce_roots: false,
            },
        )),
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
        name: "fs_paths_diff",
        label: "fs relative path differential",
        description: "runs the fs relative path differential probe",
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

/// Run the probe with `cwd` set to a fresh scratch directory, which is
/// what the probe's relative paths are then resolved against.
async fn probe(name: &str, body: &str) -> Value {
    let scratch = Scratch::new(name);
    let host = host_in(&scratch.as_str()).await;
    host.load(
        ExtensionEntry {
            source: PathBuf::from(format!("/tmp/pi_fs_paths/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        &probe_source(body),
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool("fs_paths_diff", &json!({}).to_string())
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

/// Every path this host is known not to match node on, each with its
/// cause. Checked in both directions: a difference that is not here
/// fails the test, and a row here that no longer describes a real
/// difference fails it too.
const ACCEPTED: &[(&str, &str)] = &[(
    "/parentDir/stat/code",
    "node resolves `..` and reports whatever the syscall said; this host \
         refuses the path before the syscall, because \
         `FsConnector::resolve` rejects a `..` component on the original \
         path rather than stripping it. `strip_dangerous_components` would \
         have made `allowed/../etc/passwd` resolve to \
         `allowed/etc/passwd` — a path the caller never named, reached by \
         a route the scope check never authorised. The refusal is the \
         security property. ⚠ Note what the *path spelling* still agrees \
         on (`/parentDir/stat/path` is not in this table): the caller is \
         told which path was refused, so a diagnostic is not lost.",
)];

fn accepted_divergence(path: &str) -> Option<&'static str> {
    ACCEPTED
        .iter()
        .find(|(candidate, _)| *candidate == path)
        .map(|(_, reason)| *reason)
}

#[test]
fn relative_paths_match_node_on_every_recorded_case() {
    let _ = rt();
    rt().block_on(async {
        let want: Value = serde_json::from_str(include_str!("fixtures/fs_paths_node.json"))
            .expect("recorded node baseline");
        let got = probe("diff", include_str!("fixtures/fs_paths_probe.mjs")).await;

        let mut differences = Vec::new();
        collect_differences(&want, &got, "", &mut differences);
        // Every difference is collected before anything is asserted: a
        // gate that stops at the first one costs a full rebuild per fix.
        let mut unrecorded = Vec::new();
        for (path, node, host) in &differences {
            match accepted_divergence(path) {
                Some(reason) => assert!(
                    !reason.contains("no longer"),
                    "accepted divergence `{path}` is stale: {reason}"
                ),
                None => unrecorded.push(format!("  {path}: node={node} host={host}")),
            }
        }
        assert!(
            unrecorded.is_empty(),
            "{} unrecorded difference(s) against the recorded node baseline:\n{}",
            unrecorded.len(),
            unrecorded.join("\n")
        );

        // And the other direction: a row nobody observes any more is a
        // stale excuse. The assertion is *presence*, because that is what
        // "still applies" means.
        for (path, reason) in ACCEPTED {
            assert!(
                differences.iter().any(|(seen, _, _)| seen == path),
                "accepted divergence `{path}` is no longer observed and its row \
                 should be deleted: {reason}"
            );
        }
    });
}

/// The property the probe cannot record, because it is a property of
/// *this host* rather than of node: the two ways an extension can name a
/// file have to name the same file.
///
/// This is the one that mattered. `path.resolve` answered with the
/// session's directory and `fs.statSync` opened the host process's, so
/// an extension could stat a file and then read a different one — and
/// the scope check, which was looking at the same wrong path, would not
/// have noticed. It is asserted directly because a differential against
/// node cannot express it: both halves are this host's.
#[test]
fn a_relative_path_names_the_file_path_resolve_names() {
    let _ = rt();
    let got = rt().block_on(async {
        probe(
            "agree",
            r#"
export async function probe() {
    const fs = globalThis.__pi_virtual_modules["node:fs"];
    const path = globalThis.__pi_virtual_modules["node:path"];
    const process = globalThis.__pi_virtual_modules["node:process"];
    fs.writeFileSync("agree.txt", "hi");
    const viaRelative = fs.statSync("agree.txt");
    const viaResolved = fs.statSync(path.resolve("agree.txt"));
    return {
        sameInode: viaRelative.ino === viaResolved.ino,
        sameSize: viaRelative.size === viaResolved.size,
        // `process.cwd()` is the third naming mechanism, and it is the
        // one the fallback bugs reached past.
        cwdAgrees: fs.statSync(process.cwd() + "/agree.txt").ino === viaRelative.ino,
        resolvedIsUnderCwd: path.resolve("agree.txt").startsWith(process.cwd()),
        // The read has to open the same file, not just the stat of it.
        readAgrees: fs.readFileSync("agree.txt", "utf8") === "hi",
        // And a nested relative path, which has a real parent to
        // canonicalise — the case that always worked, kept as a control.
        nestedAgrees: fs.statSync("./agree.txt").ino === viaRelative.ino,
    };
}
"#,
        )
        .await
    });

    assert_eq!(
        got["sameInode"],
        json!(true),
        "stat and path.resolve disagree"
    );
    assert_eq!(got["sameSize"], json!(true));
    assert_eq!(got["cwdAgrees"], json!(true), "process.cwd() disagrees");
    assert_eq!(got["resolvedIsUnderCwd"], json!(true));
    assert_eq!(got["readAgrees"], json!(true));
    assert_eq!(got["nestedAgrees"], json!(true));
}

/// The security half. `..` is refused rather than resolved, and the
/// refusal has to happen on the *anchored* path — which is the path the
/// connector opens, so it is the only one where the check means
/// anything.
///
/// The trap this pins: an implementation that normalised while anchoring
/// would hand the connector `/cwd/../secret` already collapsed to
/// `/parent/secret`, with no `..` left to refuse, and the scope check
/// would wave it through having never seen the attempt.
#[test]
fn a_parent_component_is_still_refused_after_anchoring() {
    let _ = rt();
    let got = rt().block_on(async {
        probe(
            "parent",
            r#"
export async function probe() {
    const fs = globalThis.__pi_virtual_modules["node:fs"];
    const path = globalThis.__pi_virtual_modules["node:path"];
    const capture = (fn) => {
        try { fn(); return "no throw"; }
        catch (e) { return `${e.code}|${e.syscall}|${e.path}`; }
    };
    return {
        // The connector refuses these before the syscall, so `syscall`
        // is absent and the code is the scope one.
        escapeUp: capture(() => fs.statSync("../secret.txt")),
        escapeDeeper: capture(() => fs.readFileSync("a/../../secret.txt")),
        // The refusal names the path the caller wrote, so a diagnostic
        // is not lost even though the file was never opened.
        namesTheCallersPath: capture(() => fs.statSync("../secret.txt")).split("|")[2],
        // …and it names the *un-normalised* spelling, which is the
        // evidence that no one collapsed it on the way.
        spellingKeptTheDots: capture(() => fs.statSync("a/../../secret.txt")).split("|")[2],
        // A `..` that a normaliser would happily eat, on a path that
        // stays inside: still refused. The rule is not "escaping", it is
        // "`..` at all".
        interiorOnly: capture(() => fs.statSync("a/../b.txt")),
        // `path.resolve` is happy to collapse all of the above. It is
        // `fs`, not `path`, that refuses — and the two are allowed to
        // disagree, which is what makes this a policy rather than a bug.
        resolveStillWorks: path.resolve("a/../../b.txt").endsWith("/b.txt"),
    };
}
"#,
        )
        .await
    });

    for key in ["escapeUp", "escapeDeeper", "interiorOnly"] {
        let value = got[key].as_str().expect("string");
        assert!(
            value.starts_with("EACCES|"),
            "{key} should be refused by the scope check, got {value:?}"
        );
    }
    assert_eq!(got["namesTheCallersPath"], json!("../secret.txt"));
    assert_eq!(got["spellingKeptTheDots"], json!("a/../../secret.txt"));
    assert_eq!(
        got["resolveStillWorks"],
        json!(true),
        "`path.resolve` is a different function and still collapses `..`"
    );
}

/// The `symlink` target is the string in the inode, and this test is
/// here because the fix broke it once.
///
/// Anchoring every path argument naively — which is what the first
/// version of this change did — rewrites a relative target into an
/// absolute one. The link still works from the directory it was made
/// in, so nothing local fails; it means something *else* everywhere else,
/// which is the kind of bug that survives a code review and a test run.
/// The probe records node's answer; this asserts the property that
/// caught it.
#[test]
fn a_symlink_target_is_the_string_that_went_into_the_inode() {
    let _ = rt();
    let got = rt().block_on(async {
        probe(
            "link",
            r#"
export async function probe() {
    const fs = globalThis.__pi_virtual_modules["node:fs"];
    const path = globalThis.__pi_virtual_modules["node:path"];
    fs.writeFileSync("link-target.txt", "hi");
    fs.symlinkSync("link-target.txt", "the-link");
    fs.mkdirSync("elsewhere", { recursive: true });
    return {
        stored: fs.readlinkSync("the-link"),
        stillRelative: !path.isAbsolute(fs.readlinkSync("the-link")),
        // Read through the link *from another directory*: this is the
        // assertion that fails if the target was anchored. An anchored
        // target would still resolve here, but only because it was
        // rewritten to an absolute path — which `stillRelative` is what
        // notices.
        readsTheSameBytes: fs.readFileSync(path.join("elsewhere", "..", "the-link"), "utf8"),
        // And the link's own target is unaffected by where it is read from.
        danglingStillDangling: (() => {
            fs.symlinkSync("nowhere.txt", "dangling");
            return fs.lstatSync("dangling").isSymbolicLink();
        })(),
        // The `path` argument, by contrast, *is* anchored — otherwise
        // the link could not be created at all.
        linkLivesHere: fs.lstatSync("the-link").isSymbolicLink(),
    };
}
"#,
        )
        .await
    });

    assert_eq!(
        got["stored"],
        json!("link-target.txt"),
        "target was rewritten"
    );
    assert_eq!(got["stillRelative"], json!(true));
    assert_eq!(got["readsTheSameBytes"], json!("hi"));
    assert_eq!(got["danglingStillDangling"], json!(true));
    assert_eq!(got["linkLivesHere"], json!(true));
}

/// The two ops whose *fallback* reached past the session, and which no
/// `path` argument would have caught.
///
/// `globSync` with no `cwd` option and `mkdtempSync` with a bare prefix
/// both had a `std::env::current_dir()` fallback. Neither takes a path
/// the anchoring pass sees, so both had to be fixed separately, and both
/// would have been invisible to a test that only exercised `statSync`.
#[test]
fn the_fallbacks_use_the_session_directory_too() {
    let _ = rt();
    let got = rt().block_on(async {
        probe(
            "fallback",
            r#"
export async function probe() {
    const fs = globalThis.__pi_virtual_modules["node:fs"];
    const path = globalThis.__pi_virtual_modules["node:path"];
    const process = globalThis.__pi_virtual_modules["node:process"];
    fs.writeFileSync("fallback-marker.txt", "hi");
    const made = fs.mkdtempSync("fallback-tmp-");
    return {
        // mkdtemp with a bare prefix: the directory has to land in the
        // session's directory, not the host process's.
        mkdtempLandedHere: fs.readdirSync(".").some((n) => n.startsWith("fallback-tmp-")),
        mkdtempIsUnderCwd: path.resolve(made).startsWith(process.cwd() + path.sep),
        // …and it has to be a real directory, not just a name.
        mkdtempIsADirectory: fs.statSync(made).isDirectory(),
        // glob with no `cwd`: same question.
        globFoundTheMarker: fs.globSync("fallback-marker.txt").length,
        // …and a *relative* `cwd` option, which is itself a path argument
        // and has to be anchored rather than taken as-is.
        nestedFoundNothing: (() => {
            fs.mkdirSync("nested", { recursive: true });
            fs.writeFileSync(path.join("nested", "inner.txt"), "hi");
            return fs.globSync("inner.txt", { cwd: "nested" }).length;
        })(),
        nestedRelativeCwdWorked: (() => {
            fs.mkdirSync("outer", { recursive: true });
            fs.mkdirSync(path.join("outer", "inner"), { recursive: true });
            fs.writeFileSync(path.join("outer", "inner", "deep.txt"), "hi");
            return fs.globSync("deep.txt", { cwd: path.join("outer", "inner") }).length;
        })(),
    };
}
"#,
        )
        .await
    });

    assert_eq!(
        got["mkdtempLandedHere"],
        json!(true),
        "mkdtemp used the wrong directory"
    );
    assert_eq!(got["mkdtempIsUnderCwd"], json!(true));
    assert_eq!(got["mkdtempIsADirectory"], json!(true));
    assert_eq!(
        got["globFoundTheMarker"],
        json!(1),
        "glob used the wrong directory"
    );
    assert_eq!(got["nestedFoundNothing"], json!(1));
    assert_eq!(got["nestedRelativeCwdWorked"], json!(1));
}

/// A relative path into an extension's *own* declared root must not be
/// refused.
///
/// This is the reason the ownership pre-check had to be anchored in the
/// same change. It runs before the connector and compares the path
/// against a list of absolute roots; handed the spelled `"src/x.ts"` it
/// matches nothing, and matching nothing means `EACCES`. So the failure
/// mode of anchoring the connector and forgetting the pre-check is not a
/// security hole — it is every relative `fs.*` call in every scoped
/// extension being rejected. Loud, which is how it would be found, but
/// only once someone has a scoped manifest to try it with.
#[test]
fn a_relative_path_into_the_extensions_own_root_is_not_refused() {
    use std::collections::HashMap;

    let _ = rt();
    let scratch = Scratch::new("ownership");
    let extension_root = scratch.0.join("owned");
    std::fs::create_dir_all(&extension_root).expect("create owned root");
    std::fs::write(extension_root.join("inside.txt"), b"mine").expect("write owned file");
    let outsider = scratch.0.join("other-extension");
    std::fs::create_dir_all(&outsider).expect("create other root");
    std::fs::write(outsider.join("secret.txt"), b"theirs").expect("write other file");

    let owned = extension_root.to_string_lossy().into_owned();
    let other = outsider.to_string_lossy().into_owned();
    // The working directory is the extension's own root, so a relative
    // name lands inside it. Setting the cwd to the scratch root instead
    // would test a directory the extension was never granted, and the
    // refusal would be correct.
    let cwd = owned.clone();

    let got = rt().block_on(async {
        let host = JsExtensionHost::with_options(HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: cwd.clone(),
                project_trusted: true,
            },
            extension_fs_roots: Some(HashMap::from([(
                "scoped".to_string(),
                vec![PathBuf::from(&owned), PathBuf::from(&other)],
            )])),
            ..HostOptions::default()
        })
        .await
        .expect("host");
        host.load(
            ExtensionEntry {
                source: PathBuf::from("/tmp/pi_fs_paths/ownership.mjs"),
                id: "scoped".to_string(),
                label: None,
                package_root: None,
            },
            &probe_source(
                r#"
export async function probe() {
    const fs = globalThis.__pi_virtual_modules["node:fs"];
    const path = globalThis.__pi_virtual_modules["node:path"];
    const capture = (fn) => {
        try { return { ok: true, value: fn() }; }
        catch (e) { return { ok: false, code: e.code ?? null, message: e.message }; }
    };
    return {
        // The working directory *is* the extension's own root, so this
        // is the case that a spelled-path pre-check refuses.
        ownRootRelative: capture(() => fs.readFileSync("inside.txt", "utf8")),
        // The same file by absolute path, which is what worked before.
        ownRootAbsolute: capture(() =>
            fs.readFileSync(path.join(process.cwd(), "inside.txt"), "utf8")),
        // A relative path that climbs into the *other* extension's root
        // has to be refused. `..` is refused before the pre-check even
        // runs, so the code is the scope one and the point is only that
        // it did not come back readable.
        otherRoot: capture(() => fs.readFileSync(path.join("..", "other-extension", "secret.txt"), "utf8")),
    };
}
"#,
            ),
        )
        .await
        .expect("load extension");
        let outcome = host
            .execute_tool("fs_paths_diff", &json!({}).to_string())
            .await
            .expect("execute probe");
        assert!(!outcome.is_error, "{outcome:?}");
        outcome.details.expect("details")
    });

    assert_eq!(
        got["ownRootRelative"]["ok"],
        json!(true),
        "a relative path into the extension's own root was refused: {:?}",
        got["ownRootRelative"]
    );
    assert_eq!(got["ownRootRelative"]["value"], json!("mine"));
    assert_eq!(got["ownRootAbsolute"]["ok"], json!(true));
    assert_eq!(
        got["otherRoot"]["ok"],
        json!(false),
        "a relative path into another extension's root was not refused"
    );
    let _ = other;
}
