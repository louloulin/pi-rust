//! `node:async_hooks` — owned by Rust, with the store class left in one
//! JavaScript fragment.
//!
//! # What is Rust here, and what the move changed
//!
//! `AsyncLocalStorage` is the only symbol real extensions import from
//! `node:async_hooks`, and it is a pure JavaScript stack discipline: this
//! host has no V8 async-hooks callbacks, so a store is visible for the
//! synchronous prefix of `run()` and not after an `await`. What moves is
//! the module contract:
//!
//! * the object itself ([`INSTALL_SCRIPT`], evaluated once at boot);
//! * the export list ([`EXPORTS`], checked name-for-name against what the
//!   script published);
//! * the `node:async_hooks` / `async_hooks` identity.
//!
//! The fragment's header records why `AsyncResource` / `createHook` /
//! `executionAsyncId` are omitted rather than faked: a `createHook` that
//! never fires would make a tracing extension report that it observed
//! nothing, instead of telling it that nothing observed.
//!
//! # Why the class stays a JavaScript fragment
//!
//! The store stack is per-instance live state read from arbitrary call
//! sites; there is nothing to compute in Rust that would not have to cross
//! the JSON bridge on every `getStore()`.

use super::VirtualModule;

/// `node:async_hooks` (and the bare `async_hooks` alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:async_hooks",
    aliases: &["async_hooks"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:async_hooks` publishes.
pub(crate) const EXPORTS: &[&str] = &[
    "AsyncLocalStorage",
    // The resource handle: an extension pairs a callback with the request
    // that scheduled it. `createHook` / `executionAsyncId` stay absent on
    // purpose — a hook that never fires would report "observed nothing"
    // instead of "nothing observed".
    "AsyncResource",
];

/// The module object and its alias.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/async_hooks-module.js"),
    "\n})();\n"
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_export_list_matches_the_script() {
        for name in EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(&format!("{name},")),
                "`{name}` is declared but the fragment does not publish it"
            );
        }
        assert_eq!(EXPORTS.len(), 2);
    }

    #[test]
    fn the_fragment_is_self_contained() {
        assert!(INSTALL_SCRIPT.contains("class AsyncLocalStorage {"));
        assert!(!INSTALL_SCRIPT.contains("__pi_buffer_ctor"));
        assert!(!INSTALL_SCRIPT.contains("host_timer"));
    }

    #[test]
    fn the_fragment_registers_both_specifiers() {
        for specifier in ["node:async_hooks", "async_hooks"] {
            assert!(
                INSTALL_SCRIPT.contains(&format!(
                    "globalThis.__pi_virtual_modules[\"{specifier}\"] ="
                )),
                "the fragment does not register `{specifier}`"
            );
        }
    }
}
