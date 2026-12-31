//! `node:fs` and `node:fs/promises` — owned by Rust, with the stream
//! shells and the argument grammar left in one JavaScript fragment.
//!
//! # What was already Rust, and what this move adds
//!
//! Every filesystem *side effect* was Rust before this file existed:
//! `fs.readFile` / `writeFile` / `appendFile` / `exists` / `readdir` /
//! `stat` / `lstat` / `mkdir` / `rm` / `unlink` / `rmdir` / `rename` /
//! `copyFile` / `realpath` are [`crate::host`]'s op table, and the writes
//! below them go through [`crate::fs_connector::FsConnector`], which is
//! where the path scope check, the ownership check, the atomic
//! write-to-temp-then-rename and the `max_write_bytes` ceiling live. What
//! the prelude still owned was the *module object* and the validation in
//! front of it, and that is what this file takes over:
//!
//! * the object itself ([`INSTALL_SCRIPT`], evaluated once at boot);
//! * the export list ([`EXPORTS`], checked name-for-name against what the
//!   script published, so a name that moves in one place and not the
//!   other is a boot failure rather than a runtime `undefined`);
//! * the `default` / alias identity (`node:fs` and `fs` are the same
//!   object; so are `node:fs/promises` and `fs/promises`).
//!
//! Nothing about the ops changed. This is the [`super::process`] move
//! applied to the largest remaining family: the contract moves, the
//! behaviour does not.
//!
//! # Why the module object stays a JavaScript fragment
//!
//! Two mechanical properties of the bridge decide it, and both were
//! measured rather than assumed.
//!
//! **The bridge is JSON, and the values are not.** `readFileSync(path,
//! { encoding: "utf8" })` has to distinguish `undefined`, `null`, `"utf8"`
//! and `{ encoding: "utf8" }` *before* anything crosses, and
//! `writeFileSync(path, data)` has to accept a live `Buffer`, a
//! `Uint8Array` or a `DataView` and reject everything else with Node's
//! `ERR_INVALID_ARG_TYPE` text. A JSON argument collapses all of those into
//! the same shape, so the gate has to run on the JavaScript side. The same
//! is true of the `Stats` and `Dirent` results: `makeStats` builds `Date`
//! objects and predicate methods, and `rquickjs-core` 0.14 still has no
//! `as_date` to build one from Rust. A prototype would not help here: a
//! `Date` has to be *constructed*, and constructing an engine builtin from
//! Rust is the one limit 0.14 has not moved.
//!
//! **Two of the exports are classes with a stream protocol.** `ReadStream`
//! and `WriteStream` extend `EventEmitter`, emit `open` / `data` / `end` /
//! `close` / `error` / `finish` on the microtask queue, and are consumed by
//! `pipe`, `for await` and `write(chunk, cb)`. `rquickjs` 0.14 *can* give a
//! Rust value a Node-shaped prototype chain — `Class::instance_proto` — so
//! this is not a case of hand-building one. It is a case of the
//! `unsafe impl JsLifetime` that `JsClass` requires meeting this crate's
//! `#![forbid(unsafe_code)]`. Left as it stands, the alternative would mean
//! re-implementing `node:events`' listener
//! accounting first. The classes stay in the fragment, and the ops beneath
//! them stay Rust — the same split `node:zlib` records for its streaming
//! half.
//!
//! # Export surface
//!
//! Node publishes 60-odd names on `node:fs`; this host publishes the 35 the
//! extension corpus calls, which is the same subset the prelude published
//! before the move — no name was dropped while moving, and the gaps are
//! rows in `docs/NODE_BUILTINS.md` rather than accidents. `promises`
//! publishes the fourteen names Node's `node:fs/promises` publishes for the
//! ops that exist here.

use super::VirtualModule;

/// `node:fs` (and the bare `fs` alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:fs",
    aliases: &["fs"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// `node:fs/promises` (and the bare `fs/promises` alias).
///
/// A separate [`VirtualModule`] rather than only an entry in the script,
/// for the same reason `node:assert/strict` is one: the host checks each
/// registered specifier's published names against a Rust list, so
/// registering it is what makes the promises surface a *contract* and not
/// just an object the script happened to build. The script publishes both
/// specifiers, so the identity `fs.promises === fsp` holds by
/// construction.
pub(crate) const PROMISES_MODULE: VirtualModule = VirtualModule {
    specifier: "node:fs/promises",
    aliases: &["fs/promises"],
    exports: PROMISES_EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:fs` publishes, in published order.
pub(crate) const EXPORTS: &[&str] = &[
    "readFileSync",
    "writeFileSync",
    "appendFileSync",
    "existsSync",
    "readdirSync",
    "statSync",
    "lstatSync",
    "openSync",
    "closeSync",
    "fstatSync",
    "fsyncSync",
    "fdatasyncSync",
    "ftruncateSync",
    // Plan P6i. `truncateSync` is the by-path spelling of `ftruncateSync`
    // and `fchmodSync` the by-descriptor spelling of `chmodSync`; both
    // reuse ops the descriptor table already had, so these are entry
    // points rather than new operations.
    "truncateSync",
    "fchmodSync",
    "readSync",
    "writeSync",
    "read",
    "write",
    "mkdirSync",
    "rmSync",
    "unlinkSync",
    "rmdirSync",
    "renameSync",
    "copyFileSync",
    "realpathSync",
    "accessSync",
    "globSync",
    "glob",
    "chmodSync",
    "chmod",
    "utimesSync",
    "utimes",
    // Plan P6i, the callback forms. Arity is node's own and is stated in
    // the fragment rather than derived from `fn.length + 1`:
    // `fs.truncate` reports 3 even though `len` is optional, and
    // `fs.fchmod` reports 3 as well.
    "truncate",
    "fchmod",
    "mkdtempSync",
    "mkdtemp",
    "watch",
    // The polling pair: `watchFile` is node's stat poll, and it is the one
    // that works where the kernel watcher does not.
    "watchFile",
    "unwatchFile",
    "createReadStream",
    "ReadStream",
    "createWriteStream",
    "WriteStream",
    "readFile",
    "writeFile",
    "appendFile",
    "readdir",
    "stat",
    "lstat",
    "open",
    "close",
    "fstat",
    "fsync",
    "fdatasync",
    "ftruncate",
    "mkdir",
    "rm",
    "unlink",
    "rmdir",
    "rename",
    "copyFile",
    "realpath",
    "access",
    "symlinkSync",
    "symlink",
    "readlinkSync",
    "readlink",
    // Plan P6i. The hard link, which is neither a symlink nor a copy: it
    // shares the inode, so the two names are the same file.
    "linkSync",
    "link",
    // Plan P6j. `cpSync` sits beside `copyFileSync` and `cp` beside
    // `copyFile` for the same reason node groups them there: they are the
    // recursive spellings of a copy, and an extension looking for one
    // looks beside the other. They are **not** `promisify`/`callbackify`
    // of each other — node's two implementations genuinely differ, and
    // the fragment says where.
    "cpSync",
    "cp",
    "promises",
    "constants",
    "Stats",
    // Plan P6e: the directory handles. `FileHandle` is **not** in this
    // list and never will be — node publishes no `fs.FileHandle`, and a
    // declared name here is a declared *export*, so listing one node does
    // not have would make `import { FileHandle } from "node:fs"` succeed
    // against a host node refuses. The class is reachable through
    // `fs/promises.open`, which is how node reaches it.
    "opendir",
    "opendirSync",
    "Dir",
];

/// Every name `node:fs/promises` publishes, in published order.
pub(crate) const PROMISES_EXPORTS: &[&str] = &[
    "readFile",
    "writeFile",
    "appendFile",
    "readdir",
    "stat",
    "lstat",
    "mkdir",
    "rm",
    "unlink",
    "rmdir",
    "rename",
    "copyFile",
    "realpath",
    "access",
    "glob",
    "chmod",
    "utimes",
    "mkdtemp",
    "symlink",
    "readlink",
    // Plan P6e. `open` resolves to a `FileHandle` and `opendir` to a
    // `Dir`; both used to be absent because a promise that resolved to a
    // bare descriptor number was not something the class-based callers
    // could use, and the class is what `runtime/fs-module.js` now defines.
    "open",
    "opendir",
    // Plan P6i. `fchmod` is deliberately **not** here: node publishes no
    // `fs/promises.fchmod` (measured on v24.16.0 — `typeof fsp.fchmod` is
    // `"undefined"`), and `FileHandle.chmod` is the promise-shaped
    // spelling of the same syscall.
    "link",
    "truncate",
    // Plan P6j. The promise form is a separate implementation, not a
    // wrapper: it awaits `options.filter` and it reports node's own
    // refusals as `NodeError` rather than as `Error`.
    "cp",
];

/// The module object, its aliases and the two stream classes.
///
/// Included verbatim from `runtime/fs-module.js` rather than restated as a
/// Rust string literal: the fragment is 700 lines of JavaScript that no
/// Rust tooling can check, so it lives in a file `node --check` can be run
/// over and this constant stays one line.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    // Node's argument validators, spliced in ahead of the module for the
    // same reason `node:assert` splices them: `fs.watch` has to refuse a
    // bad `encoding`, `signal`, `path` and `listener` with node's own
    // `ERR_INVALID_ARG_TYPE` / `ERR_INVALID_ARG_VALUE` wording and in
    // node's own order, and the four validators are shared rather than
    // restated. The fragment defines no globals — it is spliced *inside*
    // the IIFE, so it only adds names to this script's scope.
    include_str!("../../../runtime/node-errors.js"),
    include_str!("../../../runtime/fs-module.js"),
    "\n})();\n"
);

#[cfg(test)]
mod tests {
    use super::*;

    /// Every declared name is published by the script, and no declared name
    /// is a typo the boot check would catch instead. The boot compares the
    /// *live* object's keys against these lists, so this test is the cheap
    /// half: it fails in `cargo test` rather than at the first extension
    /// load.
    #[test]
    fn the_export_list_matches_the_script() {
        for name in EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(&format!("{name}:")),
                "`{name}` is declared but the fragment does not publish it"
            );
        }
        // 44 up to plan P6a; the twelve descriptor names of P6c take it
        // to 56; the three `Dir` names of P6e take it to 68; the six
        // `link` / `truncate` / `fchmod` names of P6i take it to 74; the
        // two `cp` names of P6j take it to 76. Written as an assertion
        // rather than left implicit so a family that grows an export has
        // to say so here too.
        assert_eq!(EXPORTS.len(), 78);
    }

    /// The promises object is built from the same eighteen names Node
    /// reports for `node:fs/promises`, and each one is a real entry in the
    /// fragment's `promises` literal. `glob` is the one wrapper that is not
    /// `promisify` — Node's is an async *iterator*, and the fragment
    /// supplies a generator — so the test asks for the entry, not for one
    /// particular wrapper.
    #[test]
    fn the_promises_export_list_matches_the_fragment() {
        for name in PROMISES_EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(&format!("    {name}: ")),
                "`{name}` is declared but the fragment's promises object does not publish it"
            );
        }
        assert!(INSTALL_SCRIPT.contains("    glob: globIterator,"));
        // 20 up to P6e, and the two resource-returning entries take it to
        // 22. `open` and `opendir` are the two this host refused to
        // publish before it had a class to resolve them to. P6i's
        // `link` and `truncate` take it to 24 — and `fchmod` is the one
        // that round added *nothing* for, because node has no such name.
        // P6j's `cp` takes it to 25.
        assert_eq!(PROMISES_EXPORTS.len(), 25);
    }

    /// `node:fs` and `node:fs/promises` are two specifiers over one script,
    /// so the script has to publish all four registrations itself — the
    /// host cannot add them, because the specifier list is read back from
    /// the registry the prelude and these scripts built.
    #[test]
    fn the_fragment_registers_both_specifiers_and_their_aliases() {
        for specifier in ["node:fs", "fs", "node:fs/promises", "fs/promises"] {
            assert!(
                INSTALL_SCRIPT.contains(&format!(
                    "globalThis.__pi_virtual_modules[\"{specifier}\"] ="
                )),
                "the fragment does not register `{specifier}`"
            );
        }
    }

    /// `fs.constants` is the platform's own table, and the recording is
    /// Node v24.16.0's on macOS. A transcribed number fails here; a
    /// platform difference is a `cfg` split in `host::fs_constants_json`
    /// rather than a wrong entry, which is why the test is macOS-only — a
    /// Linux run needs a Linux recording, not a relaxed assertion.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_constants_table_matches_nodes_recording() {
        let recorded: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/fs_constants_node.json"
        ))
        .expect("baseline parses");
        let got = crate::host::fs_constants_json();
        let recorded = recorded.as_object().expect("recording is an object");
        let got = got.as_object().expect("table is an object");
        assert_eq!(got.len(), recorded.len(), "key count");
        for (name, want) in recorded {
            assert_eq!(
                got.get(name),
                Some(want),
                "`fs.constants.{name}` disagrees with Node"
            );
        }
    }

    /// The fragment may only reach for what the host documents as
    /// available: the two bridge globals the prelude installs as real
    /// globals, and the module registry. A read of a prelude *lexical*
    /// binding would work in the shared realm and break under any host that
    /// evaluates the fragment in a fresh context, so the two names it does
    /// need are read out of the registry explicitly.
    /// Node publishes no `fs.FileHandle`, and this host must not invent
    /// one. The check is a negative one on both lists because the failure
    /// it guards against is quiet: a `FileHandle` on the export table
    /// would make `typeof fs.FileHandle === "function"` true where node
    /// says `undefined`, and the only extension that would notice is one
    /// already broken against node.
    #[test]
    fn file_handle_is_reachable_only_through_open() {
        assert!(
            !EXPORTS.contains(&"FileHandle"),
            "node does not publish `fs.FileHandle`; the class is reached through `open()`"
        );
        assert!(
            PROMISES_EXPORTS.contains(&"open"),
            "the class has to be reachable the way node makes it reachable"
        );
        assert!(
            INSTALL_SCRIPT.contains("class FileHandle extends Emitter"),
            "the fragment defines the class `open` resolves to"
        );
        // And the other direction: `Dir` *is* a published class on node,
        // so a host that omitted it would be the diverging one.
        assert!(EXPORTS.contains(&"Dir"));
    }

    /// The two `FileHandle` members this host does not implement, and the
    /// two `Dir` internals it does not, are named in
    /// `docs/NODE_BUILTINS.md` and in the differential fixture's own gap
    /// list. This test is the third copy of that list, and it is here so
    /// that publishing one of them is a deliberate act: the probe filters
    /// them out of the recorded prototype member list, so a class that
    /// grew one would pass the differential silently.
    #[test]
    fn the_declared_prototype_gaps_are_still_absent() {
        // Matched as a *class body* line rather than as a bare substring:
        // `fsyncSync(` contains `sync(`, and a check that loose would pass
        // for the wrong reason on the day someone renamed something.
        for name in ["getAsyncId", "readableWebStream", "sync"] {
            assert!(
                !INSTALL_SCRIPT.contains(&format!("\n    {name}(")),
                "`FileHandle.{name}` is a declared gap; adding it needs the docs and the \
                 probe's gap list updated in the same change"
            );
        }
        for name in ["processReadResult", "readSyncRecursive"] {
            assert!(
                !INSTALL_SCRIPT.contains(&format!("\n    {name}(")),
                "`Dir.{name}` is a node-internal this host does not model"
            );
        }
    }

    #[test]
    fn the_fragment_does_not_reach_into_the_prelude_scope() {
        assert!(!INSTALL_SCRIPT.contains("__pi_buffer_ctor"));
        assert!(INSTALL_SCRIPT.contains("globalThis.__pi_virtual_modules[\"node:buffer\"].Buffer"));
        assert!(INSTALL_SCRIPT
            .contains("globalThis.__pi_virtual_modules[\"node:events\"].EventEmitter"));
    }
}
