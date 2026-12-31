//! `node:test` — the test runner, running.
//!
//! A test file that imports this module really runs its tests: `test` /
//! `describe` / `it` with the four hooks, `skip` / `todo` / `only`, and
//! `mock.fn` / `mock.method`. The fragment's header records what it is not —
//! node's TAP reporter, its child-process isolation, its command line — and
//! the three names that are deliberately absent.
//!
//! It exists because twelve references in the corpus import it at the top of
//! a file, and an unimportable module fails the whole package at link time.

use super::VirtualModule;

/// `node:test` (and the bare alias).
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:test",
    aliases: &["test"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name `node:test` publishes, `default` excluded.
///
/// The default export is the `test` function itself — node's own shape — and
/// is declared by the facade rather than here, the way every other module's
/// `default` is.
pub(crate) const EXPORTS: &[&str] = &[
    "test",
    "describe",
    "it",
    "before",
    "after",
    "beforeEach",
    "afterEach",
    "mock",
    "run",
    // The three modifiers of the `test` function itself.
    "skip",
    "todo",
    "only",
];

const INSTALL_SCRIPT: &str = include_str!("../../../runtime/test-module.js");
