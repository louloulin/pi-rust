//! gitignore-aware directory walking for `find` and `grep`.
//!
//! Upstream shells out to `fd` (find) and `rg` (grep); both are built on the
//! `ignore` crate, so walking with it directly reproduces their filtering:
//! `.gitignore` / `.git/info/exclude` / the global git excludes, `.ignore`,
//! plus the tool's own ignore file (`.fdignore` / `.rgignore`). Hidden files
//! are included (`--hidden`), symlinks are not followed, and the `.git`
//! directory itself is never descended into.
//!
//! `.gitignore` normally only applies inside a git repository. `find`
//! mirrors upstream's `--no-require-git` outside a repository (so a project
//! that is not a checkout still gets its `.gitignore` honoured) and keeps the
//! git-aware default inside one, so parent rules stop at nested repository
//! boundaries.

#![cfg(not(target_arch = "wasm32"))]

use std::path::Path;

use ignore::overrides::Override;
use ignore::{Walk, WalkBuilder};

/// Walk configuration.
pub(super) struct WalkOptions<'a> {
    /// Apply `.gitignore` even outside a git repository.
    pub no_require_git: bool,
    /// Extra per-directory ignore file (`.fdignore`, `.rgignore`).
    pub custom_ignore_filename: &'a str,
    /// `--glob` style overrides, rooted at the search path.
    pub overrides: Option<Override>,
}

/// True when `path` or one of its ancestors contains a `.git` entry.
pub(super) fn is_inside_git_repo(path: &Path) -> bool {
    path.ancestors().any(|dir| dir.join(".git").exists())
}

/// A sequential, deterministic (name-sorted) walk rooted at `root`.
pub(super) fn walk(root: &Path, options: WalkOptions<'_>) -> Walk {
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .follow_links(false)
        .parents(true)
        .ignore(true)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(!options.no_require_git)
        .add_custom_ignore_filename(options.custom_ignore_filename)
        .sort_by_file_name(|a, b| a.cmp(b))
        .filter_entry(|entry| entry.depth() == 0 || entry.file_name() != ".git");
    if let Some(overrides) = options.overrides {
        builder.overrides(overrides);
    }
    builder.build()
}
