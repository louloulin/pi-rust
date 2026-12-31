//! `node:readline` — owned by Rust, with the `Interface` left in one
//! JavaScript fragment.
//!
//! # What is Rust here, and what the move changed
//!
//! The line-reading loop is fed by a *stream-like input* (`on("data")` /
//! `on("end")`), and `question()` goes through the session UI
//! (`globalThis.host_ui_input`) when no input stream was handed in. What
//! moves is the module contract:
//!
//! * the object itself ([`INSTALL_SCRIPT`], evaluated once at boot);
//! * the export list ([`EXPORTS`], checked name-for-name against what the
//!   script published);
//! * the `node:readline` / `readline` identity.
//!
//! The fragment's header records what stays a gap on purpose:
//! `terminal: true` throws `ERR_READLINE_TTY_UNSUPPORTED` (there is no TTY
//! in the embedded engine and the host owns stdin), and a host without a UI
//! fails fast from `createInterface` with `ERR_READLINE_NO_INPUT` rather
//! than handing back an interface whose promises never settle.
//!
//! # Why the `Interface` stays a JavaScript fragment
//!
//! It extends `EventEmitter`, owns a live line buffer and settles promises
//! in response to data events — live values and timing, not data.

use super::VirtualModule;

/// `node:readline` (and the bare `readline` alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:readline",
    aliases: &["readline"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:readline` publishes.
pub(crate) const EXPORTS: &[&str] = &["createInterface", "Interface"];

/// The module object and its alias.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/readline-module.js"),
    "\n})();\n"
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_export_list_matches_the_script() {
        for name in EXPORTS {
            assert!(
                INSTALL_SCRIPT.contains(&format!("{name}:")),
                "`{name}` is declared but the fragment does not publish it"
            );
        }
        assert_eq!(EXPORTS.len(), 2);
    }

    #[test]
    fn the_fragment_reads_the_registry_and_the_host_globals() {
        assert!(INSTALL_SCRIPT
            .contains("globalThis.__pi_virtual_modules[\"node:events\"].EventEmitter"));
        assert!(INSTALL_SCRIPT.contains("globalThis.host_ui_input"));
        assert!(!INSTALL_SCRIPT.contains("__pi_buffer_ctor"));
    }

    #[test]
    fn the_fragment_registers_both_specifiers() {
        for specifier in ["node:readline", "readline"] {
            assert!(
                INSTALL_SCRIPT.contains(&format!(
                    "globalThis.__pi_virtual_modules[\"{specifier}\"] ="
                )),
                "the fragment does not register `{specifier}`"
            );
        }
    }
}
