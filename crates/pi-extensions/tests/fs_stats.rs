//! `node:fs`'s `Stats`, and the link family the `lstat` half needs — the
//! differential gate for plan P6f.
//!
//! # Why `Stats` was measured before the `FileHandle` class
//!
//! `fs/promises.open` (21 corpus references) is the head of the member gap
//! list and `fs.Stats` (7) is not, so this looks like the smaller job.
//! It is the right one first for a structural reason: `Stats` is the
//! **smallest complete instance** of "a `node:*` value that node models as
//! a class and this host modelled as a bag of fields". Land it and the
//! pattern — Rust derives the data, the fragment owns the shape, the
//! differential gate pins both — is written down and paid for once, and
//! `FileHandle` / `net.Socket` / `ChildProcess` are four applications of a
//! decision rather than four parallel arguments for it.
//!
//! It is also the only way to find out whether the decision is *right*,
//! because a `Stats` is the one node class whose entire behaviour is
//! observable through reflection: its own property names and order, the
//! descriptors on two prototype levels, and what `util.inspect` prints.
//!
//! # What the previous implementation got wrong
//!
//! Three things, and the first two are the reason this was not a five-line
//! fix:
//!
//! * **Six fields instead of fourteen.** `dev`, `nlink`, `uid`, `gid`,
//!   `rdev`, `blksize`, `ino` and `blocks` were simply absent.
//! * **The predicates were own data properties.** `isFile` /
//!   `isDirectory` / `isSymbolicLink` were arrow functions on the instance,
//!   which put them in `Object.keys`, `JSON.stringify` and
//!   `util.inspect` — three places node keeps them out of. The other four
//!   predicates were missing outright.
//! * **`ctimeMs` was the creation time.** The old code documented this as
//!   a "closest portable stand-in", which made `ctimeMs === birthtimeMs`
//!   for every file and made a `chmod` invisible: `chmod` moves `ctime`
//!   and nothing else. The probe asserts that pair directly, which is the
//!   one assertion in it that plausible-looking numbers cannot fake.
//!
//! On top of that there was no `Stats` class at all, so `x instanceof
//! fs.Stats` was `false`, `fs.Stats` was `undefined`, and the result was a
//! frozen object where node's is extensible.
//!
//! # The order is not optional
//!
//! `Object.keys`, `JSON.stringify` and `util.inspect` all preserve
//! insertion order, and all three are things extensions read. The field
//! order therefore lives in the fragment (`STAT_FIELDS`) and is checked
//! against the Rust side's `FIELD_NAMES` by
//! [`the_field_order_is_written_down_once`], because the two are in
//! different files and nothing else would notice them drifting apart.
//!
//! # What the probe normalises, and why
//!
//! `dev` / `ino` / `uid` / `gid` and the sub-millisecond tail of every
//! timestamp are machine state: the recording run and the host run
//! necessarily see different inodes. They are replaced by a type tag.
//! `mode` and `size` are **not** normalised — the probe `chmod`s to `0640`
//! and writes exactly two bytes, so both are reproducible, and both are
//! fields a wrong implementation gets wrong. For the directory case
//! `mode` and `size` are tagged, because one is masked by the process
//! umask and the other is a filesystem implementation detail (64 on APFS,
//! 40 on ext4).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pi_extensions::{
    CapabilityScope, ExtensionEntry, FsConnector, FsConnectorConfig, HostOptions, JsExtensionHost,
    ToolContext,
};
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
            "pi_fs_stats/{}-{name}-{unique}",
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
/// Both halves are deliberate. The default `pass_through` connector sets
/// `follow_symlinks: false`, which makes `fs.statSync` on a symlink fail
/// with `SymlinkTraversal` — a correct answer to "may this extension
/// follow a link out of its declared roots?", and the wrong answer to
/// "what does node print for this path?". The sandbox is gated by
/// `policy_gate.rs`; this gate is about the *shape* of a `Stats`, and the
/// shape does not depend on the policy, so the policy is set to the
/// permissive one. `enforce_roots: false` with no roots is the
/// pass-through shape, which is also what an extension with no manifest
/// gets.
async fn host_in(cwd: &str) -> JsExtensionHost {
    JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: cwd.to_string(),
            project_trusted: true,
        },
        fs: Some(FsConnector::new(FsConnectorConfig {
            scope: CapabilityScope {
                roots: Vec::new(),
                follow_symlinks: true,
                max_write_bytes: None,
            },
            global_max_write_bytes: 16 * 1024 * 1024,
            enforce_roots: false,
        })),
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
        name: "fs_stats_diff",
        label: "fs stats differential",
        description: "runs the fs stats differential probe",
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

/// Run one probe body in a fresh scratch directory.
///
/// Every path the body names goes through `scratch(name)`, which is
/// prepended as a module-level helper. It has to: a *relative* path never
/// reaches the filesystem, because the connector canonicalises the parent
/// to check the scope, and the parent of a bare filename is `""`, which has
/// no canonical form. Node resolves a relative path against
/// `process.cwd()` inside the syscall; this host has no such syscall to
/// lean on, so the anchoring happens here. That gap is family-wide rather
/// than specific to `Stats` and is tracked as its own plan item; these
/// tests are about the shape of a `Stats`, so they sidestep it rather than
/// quietly depending on it.
async fn probe(name: &str, body: &str) -> Value {
    let scratch = Scratch::new(name);
    let source = format!(
        "const scratch = (name) =>\n\
         globalThis.__pi_virtual_modules[\"node:path\"].join({}, name);\n{body}",
        serde_json::to_string(&scratch.as_str()).expect("scratch path is a string"),
    );
    let host = host_in(&scratch.as_str()).await;
    host.load(
        ExtensionEntry {
            source: PathBuf::from(format!("/tmp/pi_fs_stats/{name}.mjs")),
            id: name.to_string(),
            label: None,
            package_root: None,
        },
        &source,
    )
    .await
    .expect("load probe extension");

    let outcome = host
        .execute_tool("fs_stats_diff", &json!({}).to_string())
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
                    Some(other) => {
                        collect_differences(value, other, &format!("{path}/{key}"), out);
                    }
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
/// Checked in both directions: a difference that is not here fails the
/// test, and a row here that no longer describes a real difference fails
/// it too.
const ACCEPTED: &[(&str, &str)] = &[
    (
        "/bigint/isStats",
        "the `bigint: true` form is a different node class (`BigIntStats`), \
         not a `Stats` with wider fields, and it is not implemented yet. \
         Plan P6g; until then the option is accepted and ignored, which \
         makes the result *wider* than a `Stats` rather than wrong-shaped \
         in a way an extension would act on.",
    ),
    (
        // The path is the `length` leaf rather than the array: a length
        // mismatch short-circuits the element walk, so a row registered
        // against the array itself would never be consulted and the gate
        // would fail on a difference nobody accepted.
        "/bigint/ownNames/length",
        "`BigIntStats` adds four `*Ns` fields, so it has eighteen own \
         names against a `Stats`'s fourteen. Same cause as \
         `/bigint/isStats`, and the reason it is not a matter of widening \
         two existing numbers: `*Ns` is an exact nanosecond count, and the \
         `*Ms` derivation folds seconds and nanoseconds into one `f64`, \
         which cannot be un-folded. Carrying both means a second envelope \
         on the op channel, not a wider field.",
    ),
    (
        "/bigint/sizeType",
        "`BigIntStats` reports every field as a `BigInt`. Same cause.",
    ),
    (
        "/bigint/mtimeMsType",
        "`BigIntStats` reports every field as a `BigInt`. Same cause.",
    ),
];

fn accepted_divergence(path: &str) -> Option<&'static str> {
    ACCEPTED
        .iter()
        .find(|(candidate, _)| *candidate == path)
        .map(|(_, reason)| *reason)
}

#[test]
fn stats_matches_node_on_every_recorded_case() {
    let _ = rt();
    rt().block_on(async {
        let want: Value = serde_json::from_str(include_str!("fixtures/fs_stats_node.json"))
            .expect("recorded node baseline");
        let source = probe_source(include_str!("fixtures/fs_stats_probe.mjs"));
        let got = probe("stats", &source).await;

        let mut differences = Vec::new();
        collect_differences(&want, &got, "", &mut differences);
        // `PI_FS_STATS_DUMP=1` prints every difference, accepted or not.
        // The assertion below reports only the unaccepted ones, so when a
        // row in `ACCEPTED` has quietly stopped applying, the dump is the
        // only way to see which difference moved underneath it.
        if std::env::var("PI_FS_STATS_DUMP").is_ok() {
            for (path, node, host) in &differences {
                eprintln!("{path}: node={node} host={host}");
            }
        }
        // Every difference is collected before anything is asserted. A gate
        // that stops at the first one costs a full rebuild per fix, and the
        // point of a differential is the whole shape of the difference, not
        // its first element.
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
        // "still applies" means — the polarity is the whole check, and
        // getting it backwards turns every registered row into a failure
        // the moment it is honest about what it covers.
        for (path, reason) in ACCEPTED {
            assert!(
                differences.iter().any(|(seen, _, _)| seen == path),
                "accepted divergence `{path}` is no longer observed and its row \
                 should be deleted: {reason}"
            );
        }
    });
}

/// The field order is written down twice — once in Rust, once in the
/// fragment that builds the object — and nothing in the compiler connects
/// them. The host sends a JSON *object*, and `serde_json` without
/// `preserve_order` sorts its keys alphabetically, so the order that
/// `Object.keys` and `util.inspect` report is decided entirely by the
/// JavaScript array. This is the check that keeps the two lists equal.
#[test]
fn the_field_order_is_written_down_once() {
    assert_eq!(
        string_list(
            include_str!("../runtime/fs-module.js"),
            "const STAT_FIELDS = ["
        ),
        string_list(
            include_str!("../src/fs_stats.rs"),
            "const FIELD_NAMES: &[&str] = &["
        ),
        "the fragment and the Rust derivation disagree about the field set"
    );
}

/// Pull the quoted names out of a source file that declares a list of them.
///
/// The Rust list is read out of the *source text* rather than through
/// `pi_extensions::fs_stats::FIELD_NAMES`, which is `pub(crate)` on
/// purpose: the field set is the op channel's internal contract, and the
/// only reason to name it from outside is to check it against the
/// fragment, which source text checks just as well. Widening the module to
/// `pub` would make an implementation detail a promise the crate can no
/// longer take back.
fn string_list<'a>(source: &'a str, declaration: &str) -> Vec<&'a str> {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("no `{declaration}` in the source"));
    let end = source[start..]
        .find("];")
        .unwrap_or_else(|| panic!("the list after `{declaration}` is never closed"))
        + start;
    source[start..end]
        .lines()
        .filter_map(|line| line.split('"').nth(1))
        .collect()
}

/// `fs.Stats` is a class, so the four date properties are accessors on the
/// prototype and the seven predicates are methods one level up. A host
/// that put either on the instance would still answer `stats.size` and
/// `stats.isFile()` correctly, and would be caught only by the reflection
/// in the differential — so the mechanism itself is asserted directly.
#[test]
fn the_date_properties_memoize_through_the_setter() {
    let _ = rt();
    rt().block_on(async {
        let source = r#"
export function probe() {
    const fs = globalThis.__pi_virtual_modules["node:fs"];
    const file = scratch("probe-memo.txt");
    fs.writeFileSync(file, "hi");
    const stats = fs.statSync(file);
    const before = {
        own: Object.prototype.hasOwnProperty.call(stats, "mtime"),
        inForIn: (() => { const k = []; for (const n in stats) k.push(n); return k.includes("mtime"); })(),
    };
    const first = stats.mtime;
    const after = {
        own: Object.prototype.hasOwnProperty.call(stats, "mtime"),
        descriptor: Object.getOwnPropertyDescriptor(stats, "mtime"),
        stable: stats.mtime === first,
    };
    return {
        before,
        after: {
            own: after.own,
            // The setter's `Object.defineProperty` leaves `enumerable` and
            // `configurable` at their defaults, which are both false. That
            // is why a memoized `mtime` drops out of `for...in` even though
            // the prototype accessor it replaced was enumerable.
            enumerable: after.descriptor.enumerable,
            configurable: after.descriptor.configurable,
            writable: after.descriptor.writable,
            stable: after.stable,
        },
        protoDescriptors: ["atime", "mtime", "ctime", "birthtime"].map((name) => {
            const d = Object.getOwnPropertyDescriptor(fs.Stats.prototype, name);
            return [d.enumerable, d.configurable, typeof d.get, typeof d.set];
        }),
    };
}
"#;
        let got = probe("memo", &probe_source(source)).await;
        assert_eq!(got["before"]["own"], json!(false));
        assert_eq!(got["before"]["inForIn"], json!(true));
        assert_eq!(got["after"]["own"], json!(true));
        assert_eq!(got["after"]["enumerable"], json!(false));
        assert_eq!(got["after"]["configurable"], json!(false));
        assert_eq!(got["after"]["writable"], json!(true));
        assert_eq!(got["after"]["stable"], json!(true));
        for entry in got["protoDescriptors"].as_array().expect("array") {
            assert_eq!(
                entry,
                &json!([true, true, "function", "function"]),
                "each date property is an enumerable, configurable accessor pair"
            );
        }
    });
}

/// The predicates are the only reason `mode` has to carry the file-type
/// bits, so they are tested on a file type that is not a regular file.
/// A symlink is the one this host can create without a device or a fifo,
/// and creating it is also what proves `lstat` did not follow it.
#[test]
fn the_predicates_read_mode_and_lstat_does_not_follow() {
    let _ = rt();
    rt().block_on(async {
        let source = r#"
export function probe() {
    const fs = globalThis.__pi_virtual_modules["node:fs"];
    fs.writeFileSync(scratch("target.txt"), "hi");
    // The target is stored verbatim, so it stays relative: that is what
    // makes `readlink` below a test of the stored string rather than of a
    // resolved one.
    fs.symlinkSync("target.txt", scratch("link"));
    const viaLstat = fs.lstatSync(scratch("link"));
    const viaStat = fs.statSync(scratch("link"));
    return {
        lstat: {
            isSymbolicLink: viaLstat.isSymbolicLink(),
            isFile: viaLstat.isFile(),
            isDirectory: viaLstat.isDirectory(),
            modeTypeBits: viaLstat.mode & 0o170000,
        },
        stat: {
            isSymbolicLink: viaStat.isSymbolicLink(),
            isFile: viaStat.isFile(),
        },
        readlink: fs.readlinkSync(scratch("link")),
        // A dangling link is a legal link: node creates it, and so does
        // this host, because the target is stored and never resolved.
        dangling: (() => {
            fs.symlinkSync("nowhere.txt", scratch("dangling"));
            const s = fs.lstatSync(scratch("dangling"));
            let statThrows = "no throw";
            try { fs.statSync(scratch("dangling")); } catch (e) { statThrows = `${e.code}|${e.syscall}`; }
            return { isSymbolicLink: s.isSymbolicLink(), statThrows };
        })(),
        errors: {
            readlinkOfFile: (() => { try { fs.readlinkSync(scratch("target.txt")); return "no throw"; } catch (e) { return `${e.code}|${e.syscall}`; } })(),
            readlinkOfMissing: (() => { try { fs.readlinkSync(scratch("nope.txt")); return "no throw"; } catch (e) { return `${e.code}|${e.syscall}`; } })(),
            symlinkTwice: (() => { try { fs.symlinkSync("target.txt", scratch("link")); return "no throw"; } catch (e) { return `${e.code}|${e.syscall}`; } })(),
            badType: (() => { try { fs.symlinkSync("target.txt", scratch("l3"), "nope"); return "no throw"; } catch (e) { return `${e.code}|${e.message}`; } })(),
            badTarget: (() => { try { fs.symlinkSync(42, scratch("l4")); return "no throw"; } catch (e) { return `${e.code}|${e.message}`; } })(),
        },
        arity: {
            symlinkSync: fs.symlinkSync.length,
            symlink: fs.symlink.length,
            readlinkSync: fs.readlinkSync.length,
            readlink: fs.readlink.length,
        },
    };
}
"#;
        let got = probe("predicates", &probe_source(source)).await;
        // S_IFLNK.
        assert_eq!(got["lstat"]["modeTypeBits"], json!(40960));
        assert_eq!(got["lstat"]["isSymbolicLink"], json!(true));
        assert_eq!(got["lstat"]["isFile"], json!(false));
        assert_eq!(got["lstat"]["isDirectory"], json!(false));
        // `stat` follows it, so the link's own type never shows up.
        assert_eq!(got["stat"]["isSymbolicLink"], json!(false));
        assert_eq!(got["stat"]["isFile"], json!(true));
        // The target is stored verbatim, so a relative one comes back
        // relative.
        assert_eq!(got["readlink"], json!("target.txt"));
        assert_eq!(got["dangling"]["isSymbolicLink"], json!(true));
        assert_eq!(got["dangling"]["statThrows"], json!("ENOENT|stat"));
        assert_eq!(got["errors"]["readlinkOfFile"], json!("EINVAL|readlink"));
        assert_eq!(got["errors"]["readlinkOfMissing"], json!("ENOENT|readlink"));
        assert_eq!(got["errors"]["symlinkTwice"], json!("EEXIST|symlink"));
        assert_eq!(
            got["errors"]["badType"],
            json!("ERR_INVALID_ARG_VALUE|The argument 'type' must be one of: 'dir', 'file', 'junction', null, undefined. Received 'nope'")
        );
        assert_eq!(
            got["errors"]["badTarget"],
            json!("ERR_INVALID_ARG_TYPE|The \"target\" argument must be of type string or an instance of Buffer or URL. Received type number (42)")
        );
        assert_eq!(got["arity"]["symlinkSync"], json!(3));
        assert_eq!(got["arity"]["symlink"], json!(4));
        assert_eq!(got["arity"]["readlinkSync"], json!(2));
        assert_eq!(got["arity"]["readlink"], json!(3));
    });
}

/// `chmod` is the only syscall in the probe that moves `ctime` and nothing
/// else, which makes it the one way to tell a real inode-change time from
/// a stand-in. The old implementation answered `ctimeMs` with the creation
/// time and passed every other assertion in this file.
#[test]
fn chmod_moves_ctime_and_nothing_else() {
    let _ = rt();
    rt().block_on(async {
        let source = r#"
export function probe() {
    const fs = globalThis.__pi_virtual_modules["node:fs"];
    const file = scratch("c.txt");
    fs.writeFileSync(file, "hi");
    fs.chmodSync(file, 0o640);
    const before = fs.statSync(file);
    // Coarse-grained filesystem clocks (a few ms on Linux) can give both
    // chmods the same ctime; leave the clock room to tick.
    const tick = Date.now();
    while (Date.now() - tick < 25) {}
    fs.chmodSync(file, 0o604);
    const after = fs.statSync(file);
    return {
        ctimeMoved: after.ctimeMs !== before.ctimeMs,
        ctimeDiffersFromBirth: after.ctimeMs !== after.birthtimeMs,
        ctimeAtLeastBirth: after.ctimeMs >= after.birthtimeMs,
        mtimeUnchanged: after.mtimeMs === before.mtimeMs,
        modeFollowsChmod: after.mode === 0o100604,
        isFile: after.isFile(),
    };
}
"#;
        let got = probe("chmod", &probe_source(source)).await;
        assert_eq!(got["ctimeMoved"], json!(true), "chmod moves ctime");
        assert_eq!(
            got["ctimeDiffersFromBirth"],
            json!(true),
            "ctimeMs is the inode change time, not the creation time"
        );
        assert_eq!(got["ctimeAtLeastBirth"], json!(true));
        assert_eq!(got["mtimeUnchanged"], json!(true));
        assert_eq!(got["modeFollowsChmod"], json!(true));
        assert_eq!(got["isFile"], json!(true));
    });
}
