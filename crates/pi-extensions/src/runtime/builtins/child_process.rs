//! `node:child_process` — owned by Rust, with the process shapes left in one
//! JavaScript fragment.
//!
//! # What is Rust here, and what the move changed
//!
//! The side effects were already Rust: `child_process.exec` /
//! `execFile` / `spawn` / `spawnSync` and the `host_exec`-backed variants are
//! [`crate::host`]'s op table, bounded by the host's per-call timeout, and
//! `spawn`'s pipes are drained by the `host_child_read` / `host_child_wait`
//! host imports. What the prelude owned was the module object and every
//! Node-shaped piece of it, and that is what this file takes over:
//!
//! * the object itself ([`INSTALL_SCRIPT`], evaluated once at boot);
//! * the export list ([`EXPORTS`], checked name-for-name against what the
//!   script published, so a name that moves in one place and not the other
//!   is a boot failure rather than a runtime `undefined`);
//! * the `node:child_process` / `child_process` identity.
//!
//! This is the [`super::fs`] move applied to the family the ecosystem
//! imports most after `fs` itself (159 import sites in the installed npm
//! corpus), and it is deliberately narrow: no behaviour changed, and every
//! divergence from Node the fragment documents — the per-call timeout, the
//! SIGKILL-only `kill()`, buffered `spawn` pipes, no `stdio` inheritance
//! beyond a replay, no `fork` — stays exactly as it was, with
//! `docs/NODE_BUILTINS.md` as the record.
//!
//! # Why the module object stays a JavaScript fragment
//!
//! Same two mechanical reasons as `fs`, and one of its own.
//!
//! `ChildProcess` is an `EventEmitter` with a live stream surface
//! (`stdout` / `stderr` / `stdin` shapes, `on("exit" | "close" | "error")`,
//! `kill()`, `pid`). The prototype chain itself is not the obstacle. The
//! 0.12.2-era claim — that `rquickjs-core` could not graft one onto a Rust
//! value without re-implementing `node:events`' listener accounting first —
//! is stale; `Class::instance_proto` grafts the real JavaScript chain, and
//! the accounting would be inherited rather than rewritten. What blocks the
//! move is the `unsafe impl JsLifetime` that `JsClass` asks for against this
//! crate's `#![forbid(unsafe_code)]`. The callback and promise forms
//! are `promisify` / `callbackify` adapters over the same buffer, and those
//! are JavaScript-level contracts about *when* a callback runs, not about
//! what the host does.
//!
//! The options objects are the third: `spawn(file, args, { cwd, env, stdio,
//! shell, timeout, maxBuffer })` mixes live values (a `stdio` array of
//! streams) with strings that must be validated before they cross, and the
//! JSON bridge collapses `undefined` into "absent" either way.
//!
//! The op table is the primitive and stays put; the contract moves.

use super::VirtualModule;

/// `node:child_process` (and the bare `child_process` alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:child_process",
    aliases: &["child_process"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:child_process` publishes.
///
/// Node publishes a superset (`execFileSync` options, `fork`, `send`); the
/// fragment's own header records which of the gaps are deliberate. `fork`
/// is present as a named thrower rather than absent, so a caller that
/// probes for it gets Node's "not a function" only where Node itself has no
/// IPC channel to give it.
pub(crate) const EXPORTS: &[&str] = &[
    "exec",
    "execFile",
    "execSync",
    "execFileSync",
    "spawn",
    "spawnSync",
    "ChildProcess",
    "fork",
];

/// The module object, its alias and the `ChildProcess` class.
///
/// Included verbatim from `runtime/child_process-module.js`: 700 lines of
/// JavaScript no Rust tooling can check, so it lives in a file `node
/// --check` can be run over and this constant stays three lines.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/child_process-module.js"),
    "\n})();\n"
);

#[cfg(test)]
mod tests {
    use super::*;

    /// Every declared name is published by the script, so a rename in one
    /// place cannot wait for the boot check to catch it.
    #[test]
    fn the_export_list_matches_the_script() {
        for name in EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(&format!("{name}:")),
                "`{name}` is declared but the fragment does not publish it"
            );
        }
        assert_eq!(EXPORTS.len(), 8);
    }

    /// The fragment is its own script, evaluated in the same realm but
    /// outside the prelude's lexical scope, so it may only read the
    /// registry and the host globals.
    #[test]
    fn the_fragment_does_not_reach_into_the_prelude_scope() {
        assert!(!INSTALL_SCRIPT.contains("__pi_buffer_ctor"));
        assert!(INSTALL_SCRIPT.contains("globalThis.__pi_virtual_modules[\"node:buffer\"].Buffer"));
        assert!(INSTALL_SCRIPT
            .contains("globalThis.__pi_virtual_modules[\"node:events\"].EventEmitter"));
        assert!(INSTALL_SCRIPT.contains("globalThis.host_child_read"));
        assert!(INSTALL_SCRIPT.contains("globalThis.host_child_wait"));
    }

    /// Both specifiers are registered by the script, because the host reads
    /// the specifier list back out of the registry the scripts built.
    #[test]
    fn the_fragment_registers_both_specifiers() {
        for specifier in ["node:child_process", "child_process"] {
            assert!(
                INSTALL_SCRIPT.contains(&format!(
                    "globalThis.__pi_virtual_modules[\"{specifier}\"] ="
                )),
                "the fragment does not register `{specifier}`"
            );
        }
    }
}
