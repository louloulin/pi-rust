//! `node:timers` and `node:timers/promises` — owned by Rust, with the two
//! module objects left in one JavaScript fragment.
//!
//! # What is Rust here, and what the move changed
//!
//! The actual scheduling is already Rust: `host_timer_after` /
//! `host_timer_clear` are host imports and the prelude installs them as
//! `globalThis.setTimeout` / `setInterval` / `clearTimeout` /
//! `clearInterval`. What was left was the two module *namespaces*, which
//! matter because `import { setTimeout } from "node:timers"` must give the
//! module, not the global:
//!
//! * the objects ([`INSTALL_SCRIPT`], evaluated once at boot);
//! * the export lists ([`EXPORTS`] and [`PROMISES_EXPORTS`], checked
//!   name-for-name against what the script published);
//! * the `node:timers` / `timers` and `node:timers/promises` /
//!   `timers/promises` identities.
//!
//! The fragment reads `globalThis.setTimeout` and friends rather than the
//! prelude's `__pi_set_timeout` / `__pi_clear_timer` lexical bindings —
//! those are the same functions, and a Rust-owned fragment may not depend
//! on the prelude's scope. It also builds its own `AbortError`, because
//! the prelude's `makeAbortError` is likewise a lexical binding.
//!
//! `setImmediate` stays a zero-delay timer: Node runs it in the check
//! phase after current I/O, which a host with one runtime and no event-loop
//! phases cannot express. That is a recorded divergence, not an oversight.

use super::VirtualModule;

/// `node:timers` (and the bare `timers` alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:timers",
    aliases: &["timers"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// `node:timers/promises` (and the bare `timers/promises` alias).
///
/// A separate registration over the same script, for the same reason
/// `node:fs/promises` is: the boot checks every registered specifier's
/// published names, so registering it is what makes the promise surface a
/// contract rather than an object that happens to exist.
pub(crate) const PROMISES_MODULE: VirtualModule = VirtualModule {
    specifier: "node:timers/promises",
    aliases: &["timers/promises"],
    exports: PROMISES_EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:timers` publishes.
pub(crate) const EXPORTS: &[&str] = &[
    "setTimeout",
    "clearTimeout",
    "setInterval",
    "clearInterval",
    "setImmediate",
    "clearImmediate",
    "promises",
];

/// Every name `node:timers/promises` publishes.
pub(crate) const PROMISES_EXPORTS: &[&str] = &["setTimeout", "setImmediate"];

/// The two module objects and their aliases.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/timers-module.js"),
    "\n})();\n"
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_export_list_matches_the_script() {
        for name in EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(&format!("{name}:"))
                    || INSTALL_SCRIPT.contains(&format!("{name}(")),
                "`{name}` is declared but the fragment does not publish it"
            );
        }
        assert_eq!(EXPORTS.len(), 7);
        assert_eq!(PROMISES_EXPORTS.len(), 2);
    }

    /// The fragment reads the host globals the prelude installed (the same
    /// functions), not the prelude's lexical bindings.
    #[test]
    fn the_fragment_reads_the_host_globals() {
        assert!(INSTALL_SCRIPT.contains("globalThis.setTimeout"));
        assert!(INSTALL_SCRIPT.contains("globalThis.clearTimeout"));
        assert!(!INSTALL_SCRIPT.contains("__pi_set_timeout"));
        assert!(!INSTALL_SCRIPT.contains("makeAbortError()"));
    }

    #[test]
    fn the_fragment_registers_all_four_specifiers() {
        for specifier in [
            "node:timers",
            "timers",
            "node:timers/promises",
            "timers/promises",
        ] {
            assert!(
                INSTALL_SCRIPT.contains(&format!(
                    "globalThis.__pi_virtual_modules[\"{specifier}\"] ="
                )),
                "the fragment does not register `{specifier}`"
            );
        }
    }
}
