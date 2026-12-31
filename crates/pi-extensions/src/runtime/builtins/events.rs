//! `node:events` — owned by Rust, with the `EventEmitter` class left in one
//! JavaScript fragment.
//!
//! # What is Rust here, and what the move changed
//!
//! Nothing about `node:events` is a side effect: the class holds live
//! listener functions, emits into the microtask queue and is extended by
//! `node:stream`'s classes and by `node:readline`'s `Interface`. What the
//! prelude owned was the object extensions and the module surface, and
//! that is what this file takes over:
//!
//! * the object itself ([`INSTALL_SCRIPT`], evaluated once at boot);
//! * the export list ([`EXPORTS`], checked name-for-name against what the
//!   script published, so a name that moves in one place and not the other
//!   is a boot failure rather than a runtime `undefined`);
//! * the `node:events` / `events` identity.
//!
//! This is the [`super::fs`] move applied to the family `node:stream`,
//! `node:readline` and `node:child_process` all extend, and it is
//! deliberately narrow: no behaviour changed.
//!
//! # Why the class stays a JavaScript fragment
//!
//! The listener table is a map from event name to *live functions*, and
//! `emit` has to call them with the emitter's own `this` — values the JSON
//! op bridge cannot carry. `once` wrappers, `Symbol`-keyed events,
//! `captureRejections` and the `newListener` / `removeListener` ordering
//! are all contracts about identity and timing, not about data.
//!
//! The registry order in [`super::registry`] matters here more than for
//! most families: `node:stream`, `node:readline`, `node:fs` and
//! `node:child_process` read `EventEmitter` out of
//! `globalThis.__pi_virtual_modules` while their own fragments evaluate, so
//! this module installs before all of them.

use super::VirtualModule;

/// `node:events` (and the bare `events` alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:events",
    aliases: &["events"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:events` publishes.
///
/// Node publishes more (`EventEmitterAsyncResource`, `setMaxListeners`,
/// `getMaxListeners`, `errorMonitor`, `init`); the fragment's header records
/// which of the gaps are deliberate. The five names here are the ones the
/// installed npm corpus calls.
pub(crate) const EXPORTS: &[&str] = &[
    "EventEmitter",
    "once",
    "on",
    "getEventListeners",
    "addAbortListener",
    // The module-level trio: the corpus reads `defaultMaxListeners` and
    // calls both accessors, and they are what makes
    // `events.setMaxListeners(n)` with no emitters mean "the default".
    "getMaxListeners",
    "setMaxListeners",
    "defaultMaxListeners",
];

/// The module object, its alias and the `EventEmitter` class.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/events-module.js"),
    "\n})();\n"
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_export_list_matches_the_script() {
        // The fragment publishes most names in shorthand form (`once,`
        // rather than `once: once`), and `defaultMaxListeners` through an
        // `Object.defineProperty` accessor — so the check accepts a
        // shorthand mention or the quoted name. The *runtime* check (what
        // the module object actually carries, compared with this list) is
        // the real gate; this one is here to catch a name added to the list
        // and forgotten in the fragment.
        for name in EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(&format!("{name}:"))
                    || INSTALL_SCRIPT.contains(&format!("{name},"))
                    || INSTALL_SCRIPT.contains(&format!("\"{name}\""))
                    || INSTALL_SCRIPT.contains(&format!("{name}\n")),
                "`{name}` is declared but the fragment does not publish it"
            );
        }
        assert_eq!(EXPORTS.len(), 8);
    }

    /// The fragment is its own script, evaluated outside the prelude's
    /// lexical scope, so it may only read the registry and the host globals.
    #[test]
    fn the_fragment_does_not_reach_into_the_prelude_scope() {
        // The class has to be declared here rather than taken from the
        // prelude, and its name is the contract: measured on node
        // v24.16.0, the last link of `net.Socket`'s prototype chain is a
        // constructor called `EventEmitter`, so `constructor.name` and
        // anything that walks the chain for a base class see that string.
        assert!(INSTALL_SCRIPT.contains("class EventEmitter {"));
        assert!(!INSTALL_SCRIPT.contains("__pi_buffer_ctor"));
    }

    #[test]
    fn the_fragment_registers_both_specifiers() {
        for specifier in ["node:events", "events"] {
            assert!(
                INSTALL_SCRIPT.contains(&format!(
                    "globalThis.__pi_virtual_modules[\"{specifier}\"] ="
                )),
                "the fragment does not register `{specifier}`"
            );
        }
    }
}
