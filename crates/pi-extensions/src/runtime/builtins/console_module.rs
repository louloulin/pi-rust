//! `node:console` — the same console, as a module.
//!
//! # Where the implementation lives
//!
//! The `util` module builds the `console` *global* (`util-module.js`), so
//! that an extension's bare `console.log` works before any import. This
//! module publishes that same instance the way `node:console` does: the
//! `Console` class, every method as a module export, and the global
//! instance as the default.
//!
//! One implementation, three shapes — a module that re-derived the methods
//! would drift from the global the first time either changed.

use super::VirtualModule;

/// `node:console` (and the bare alias).
///
/// Registered *after* `util` in the registry: the script reads the global
/// the util fragment installs, so the order is load-bearing.
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:console",
    aliases: &["console"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:console` publishes, `default` excluded.
///
/// The method list is the global console's own — whatever the util fragment
/// installed — plus the `Console` class. The script copies the methods by
/// enumeration, so a method the util module grows is exported here without
/// this list naming it again; the list is what the *link check* requires a
/// caller to be able to rely on, which is why it names the methods the
/// corpus imports.
pub(crate) const EXPORTS: &[&str] = &[
    "Console",
    "log",
    "error",
    "warn",
    "info",
    "debug",
    "trace",
    "dir",
    "assert",
    "group",
    "groupCollapsed",
    "groupEnd",
];

const INSTALL_SCRIPT: &str = r#"
(() => {
  if (typeof globalThis.console !== "object" || globalThis.console === null) return;

  const globalConsole = globalThis.console;
  const mod = {};

  // Every own function of the global becomes a module export, bound so the
  // module shape behaves like node's: `import { log } from "node:console"`
  // is a usable function without a receiver.
  // The methods live on `Console.prototype`, not on the instance: node's
  // console is a class, and the util fragment's is too. Walking own
  // properties would find nothing but the class back-reference — which is
  // exactly what this did first, and why the module published one name.
  // `constructor` is skipped: it is a real own name on every prototype but
  // is not part of node's export list.
  const levels = [globalConsole, Object.getPrototypeOf(globalConsole)];
  for (const level of levels) {
    if (level === null || level === undefined) continue;
    for (const name of Object.getOwnPropertyNames(level)) {
      if (name === "constructor") continue;
      const value = level[name];
      if (typeof value === "function" && mod[name] === undefined) {
        mod[name] = value.bind(globalConsole);
      }
    }
  }
  if (typeof globalConsole.Console === "function") {
    mod.Console = globalConsole.Console;
  }
  // The default export is the instance itself — `import console from
  // "node:console"` on node answers the same object `globalThis.console`
  // is, and identity is the thing a caller can check.
  mod.default = globalConsole;

  globalThis.__pi_virtual_modules["node:console"] = mod;
  globalThis.__pi_virtual_modules["console"] = mod;
})();
"#;
