//! `node:vm` — disabled, in the reference implementation's form: the module
//! object exists so a bundled dependency's import links, every entry point
//! that would run code throws with the reason, and `createContext` returns
//! the sandbox it was handed (inert — the caller gets its own object back).
//!
//! The extension host runs extension code inside one sandbox already; a
//! nested `vm` context either breaks out of it or is a second host, so
//! neither is offered. What dependents need at *load* time is the names:
//! a missing specifier fails the whole bundle even when the extension never
//! exercises the import at runtime.
//!
//! The export list ([`EXPORTS`]) is checked name-for-name against the
//! fragment ([`INSTALL_SCRIPT`]) at boot.

use super::VirtualModule;

/// `node:vm` (and the bare `vm` alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:vm",
    aliases: &["vm"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// The reference module's surface: three throwing runners, the inert
/// `createContext`, and the throwing `Script` constructor.
pub(crate) const EXPORTS: &[&str] = &[
    "runInContext",
    "runInNewContext",
    "runInThisContext",
    "createContext",
    "Script",
];

/// The module object and its alias.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/vm-module.js"),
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
        assert_eq!(EXPORTS.len(), 5);
    }

    #[test]
    fn the_fragment_registers_both_specifiers() {
        for specifier in ["node:vm", "vm"] {
            assert!(
                INSTALL_SCRIPT.contains(&format!(
                    "globalThis.__pi_virtual_modules[\"{specifier}\"] ="
                )),
                "the fragment does not register `{specifier}`"
            );
        }
    }

    #[test]
    fn the_runners_throw_and_create_context_does_not() {
        assert!(
            INSTALL_SCRIPT.matches("unsupported(").count() >= 4,
            "runInContext / runInNewContext / runInThisContext / Script must all refuse"
        );
        assert!(
            INSTALL_SCRIPT.contains("return sandbox || {};"),
            "createContext is the one inert entry and must answer"
        );
        assert!(
            INSTALL_SCRIPT.contains("nested script contexts"),
            "every refusal must explain why"
        );
    }
}
