//! `node:sqlite` — the synchronous database API, as a virtual module.
//!
//! The engine is [`crate::sqlite`] over `rusqlite`; this is the module that
//! publishes the `DatabaseSync` / `StatementSync` objects over the host ops.
//! The fragment's header records the three deliberate divergences.

use super::VirtualModule;

/// `node:sqlite` (and the bare alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:sqlite",
    aliases: &["sqlite"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:sqlite` publishes, `default` excluded.
///
/// Node's list is these two plus the promised-API additions the host does
/// not implement (`createFunction`, `createSession`, `backup`); the
/// fragment's header says why, and `docs/NODE_BUILTINS.md` carries the row.
pub(crate) const EXPORTS: &[&str] = &["DatabaseSync", "StatementSync"];

const INSTALL_SCRIPT: &str = include_str!("../../../runtime/sqlite-module.js");
