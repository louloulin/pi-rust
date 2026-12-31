//! `node:module` — owned by Rust, with the CommonJS facade left in one
//! JavaScript fragment.
//!
//! # What is Rust here, and what the move changed
//!
//! Nothing about `node:module` is a side effect: every name it publishes is
//! a question about the *virtual module map* (`createRequire` resolves the
//! bridged builtins and SDK modules, `isBuiltin` asks whether the host can
//! resolve a specifier, `builtinModules` lists what it can, and `Module` is
//! the store `require.cache` mocks write into). So the move is the same
//! contract move as [`super::fs`] and [`super::child_process`]:
//!
//! * the object itself ([`INSTALL_SCRIPT`], evaluated once at boot);
//! * the export list ([`EXPORTS`], checked name-for-name against what the
//!   script published, so a name that moves in one place and not the other
//!   is a boot failure rather than a runtime `undefined`);
//! * the `node:module` / `module` identity.
//!
//! The fragment reads `globalThis.__pi_virtual_modules` directly — it
//! never touched a prelude lexical binding — so the extraction is verbatim
//! and the behaviour is unchanged.
//!
//! # Why the module object stays a JavaScript fragment
//!
//! `createRequire` returns a *function with properties* (`resolve`, `cache`,
//! `main`) whose identity matters: `require.cache` has to be the same object
//! as `Module._cache`, and `Module` has to be a constructor an extension can
//! call with `new`. Those are live JavaScript values held by other live
//! values, which the JSON op bridge cannot carry; and `builtinModules` is an
//! accessor whose value is computed from the registry at read time, so it
//! must not be snapshotted while the facade evaluates (the boot's
//! `accessors` list exists exactly for this shape).
//!
//! The contract moves; the values stay where the values live.

use super::VirtualModule;

/// `node:module` (and the bare `module` alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:module",
    aliases: &["module"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:module` publishes.
///
/// `builtinModules` is an accessor property rather than a data property, so
/// the boot records it as an implemented name but does not read its value
/// while the facade is being built.
pub(crate) const EXPORTS: &[&str] = &[
    "createRequire",
    "isBuiltin",
    "Module",
    "builtinModules",
    // Answers `{status: "disabled", message}`: this host's cache is the
    // bytecode cache, and a caller that branches on the status must not be
    // told a cache is enabled that this host would not be filling.
    "enableCompileCache",
    // The `_`-prefixed internal a bundled dependency uses to decide where to
    // look; the walk is node's own and costs a few `path.join`s.
    "_nodeModulePaths",
    // The synchronous ESM hooks. The loader consults them through the same
    // `Ctx` rquickjs hands it, so a `resolve` hook can answer a specifier and
    // a `load` hook can answer with source. `module.register` (the async
    // loader-thread spelling) stays absent — see the header.
    "registerHooks",
];

/// The module object and its alias.
///
/// Included verbatim from `runtime/module-module.js`: the header of that
/// file records which upstream consumers depend on which shape, including
/// the `registerHooks` chain and why `register` stays absent.
const INSTALL_SCRIPT: &str = concat!(
    "(() => {\n",
    include_str!("../../../runtime/module-module.js"),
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
                INSTALL_SCRIPT.contains(name),
                "`{name}` is declared but the fragment does not publish it"
            );
        }
        assert_eq!(EXPORTS.len(), 7);
    }

    /// The fragment is its own script, evaluated in the same realm but
    /// outside the prelude's lexical scope, so it may only read the
    /// registry. This is what made the extraction verbatim.
    #[test]
    fn the_fragment_reads_only_the_registry() {
        assert!(INSTALL_SCRIPT.contains("globalThis.__pi_virtual_modules[key]"));
        assert!(!INSTALL_SCRIPT.contains("__pi_buffer_ctor"));
        assert!(!INSTALL_SCRIPT.contains("__pi_events_module"));
    }

    /// Both specifiers are registered by the script, because the host reads
    /// the specifier list back out of the registry the scripts built.
    #[test]
    fn the_fragment_registers_both_specifiers() {
        for specifier in ["node:module", "module"] {
            assert!(
                INSTALL_SCRIPT.contains(&format!(
                    "globalThis.__pi_virtual_modules[\"{specifier}\"] ="
                )),
                "the fragment does not register `{specifier}`"
            );
        }
    }
}
