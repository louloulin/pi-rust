//! Which files a declared package contributes to the extension load.
//!
//! The behavior these pin is not a stylistic choice. Upstream asks a
//! directory what it declares (`resolveExtensionEntries`) *before* walking
//! it, and a directory that declares something is never also enumerated.
//! Skipping that question is invisible on a package whose root holds one
//! entry and catastrophic on one whose root holds twelve helpers — the real
//! `@plannotator/pi-extension` is the second shape, and every helper dies
//! with "ESM extension must `export default` a factory function".
//!
//! Every test builds a real package tree on disk and asserts the exact list
//! of files `package_extension_files` produces. A count would absorb a new
//! failure as `+1`; a named-file assertion puts the wrong name in the
//! failure message, which is the thing a reader needs.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use pi_coding_agent::packages::package_extension_files;

static SCRATCH_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn scratch_dir() -> PathBuf {
    let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "pi_package_resources/{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir.canonicalize().expect("canonicalize scratch dir")
}

fn write(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent");
    }
    std::fs::write(&path, contents).expect("write file");
}

/// The paths `package_extension_files` produced, relative to `root`, so a
/// failure message reads as a package-relative name rather than a temp path.
fn relative_to(root: &Path, paths: Vec<PathBuf>) -> Vec<String> {
    paths
        .iter()
        .map(|p| {
            p.strip_prefix(root)
                .unwrap_or(p)
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The short-circuit
// ---------------------------------------------------------------------------

/// A package whose root declares `"./"` contributes its index and nothing
/// else, however many sibling `.ts` files it ships.
///
/// This is `@plannotator/pi-extension` verbatim: `pi.extensions: ["./"]`,
/// twelve top-level `.ts` files, exactly one of which is the extension.
/// A walk-first implementation returns all twelve and every helper but one
/// fails to load.
#[test]
fn a_package_root_that_declares_itself_contributes_only_its_index() {
    let dir = scratch_dir();
    write(
        &dir,
        "package.json",
        r#"{"name":"acme/ext","pi":{"extensions":["./"]}}"#,
    );
    write(&dir, "index.ts", "export default function () {}\n");
    for helper in ["config", "server", "tool-scope", "assistant-message"] {
        write(&dir, &format!("{helper}.ts"), "export const x = 1;\n");
    }
    write(&dir, "todo-providers/index.ts", "export const y = 1;\n");

    let found = relative_to(&dir, package_extension_files(&dir));

    assert_eq!(
        found,
        vec!["index.ts".to_string()],
        "the manifest answers first, so the eleven helpers beside the index \
         are never evaluated. A walk-first implementation lists all of them."
    );
}

/// The declared entry may name a directory that is not the package root, and
/// that directory's own declaration is what counts.
#[test]
fn a_manifest_entry_naming_a_directory_uses_that_directories_declaration() {
    let dir = scratch_dir();
    write(
        &dir,
        "package.json",
        r#"{"name":"acme/ext","pi":{"extensions":["./src/extension"]}}"#,
    );
    write(
        &dir,
        "src/extension/index.ts",
        "export default function () {}\n",
    );
    write(&dir, "src/extension/helper.ts", "export const x = 1;\n");
    // A `.ts` file at the package root is not covered by the manifest and
    // must not sneak in.
    write(&dir, "root-stray.ts", "export default function () {}\n");

    let found = relative_to(&dir, package_extension_files(&dir));

    assert_eq!(found, vec!["src/extension/index.ts".to_string()]);
}

/// A directory entry with no `main` lands on `index.ts`; one with a `main`
/// lands there instead.
#[test]
fn a_directory_entry_resolves_through_package_json_main_before_index() {
    let with_main = scratch_dir();
    write(
        &with_main,
        "package.json",
        r#"{"name":"acme/a","main":"./boot.ts","pi":{"extensions":["./"]}}"#,
    );
    write(&with_main, "boot.ts", "export default function () {}\n");
    write(&with_main, "index.ts", "export default function () {}\n");
    assert_eq!(
        relative_to(&with_main, package_extension_files(&with_main)),
        vec!["boot.ts".to_string()],
        "a `main` is a more specific declaration than `index`, the way Node \
         resolves a directory import"
    );

    let without_main = scratch_dir();
    write(
        &without_main,
        "package.json",
        r#"{"name":"acme/b","pi":{"extensions":["./"]}}"#,
    );
    write(&without_main, "index.ts", "export default function () {}\n");
    assert_eq!(
        relative_to(&without_main, package_extension_files(&without_main)),
        vec!["index.ts".to_string()],
    );
}

/// A declared directory that has no entry point at all contributes nothing,
/// rather than falling back to enumerating it.
#[test]
fn a_declared_directory_with_no_entry_point_contributes_nothing() {
    let dir = scratch_dir();
    write(
        &dir,
        "package.json",
        r#"{"name":"acme/ext","pi":{"extensions":["./"]}}"#,
    );
    // No index.*, no main — but there are perfectly good-looking .ts files.
    write(&dir, "helper.ts", "export const x = 1;\n");

    assert_eq!(
        package_extension_files(&dir),
        Vec::<PathBuf>::new(),
        "falling back to the walk here is the exact behavior this whole \
         module exists to remove: a declared directory with no entry point is \
         a broken package, and enumerating it turns one broken package into \
         N load failures"
    );
}

// ---------------------------------------------------------------------------
// The walk, for packages that declare nothing
// ---------------------------------------------------------------------------

/// A manifest entry may name a directory that declares nothing itself; that
/// directory is walked one level deep, top-level `.ts` / `.js` files are
/// entries, and a subdirectory contributes what it declares.
#[test]
fn a_manifest_entry_naming_a_bare_directory_walks_it_one_level_deep() {
    let dir = scratch_dir();
    write(
        &dir,
        "package.json",
        r#"{"name":"acme/ext","pi":{"extensions":["./src"]}}"#,
    );
    // `src` declares nothing: no manifest, no index, so the walk runs.
    write(&dir, "src/one.ts", "export default function () {}\n");
    write(&dir, "src/two.js", "export default function () {}\n");
    write(&dir, "src/README.md", "not an extension\n");
    write(&dir, "src/deep/index.ts", "export default function () {}\n");
    // Helpers below a declared entry are not entries themselves.
    write(&dir, "src/deep/helper.ts", "export const x = 1;\n");

    let found = relative_to(&dir, package_extension_files(&dir));

    assert_eq!(
        found,
        vec![
            "src/deep/index.ts".to_string(),
            "src/one.ts".to_string(),
            "src/two.js".to_string(),
        ],
        "the walk is one level deep and sorted, so load order is a property \
         of the package rather than of readdir order"
    );
}

/// Dot entries and `node_modules` are skipped, so neither a hidden helper
/// nor an installed dependency's own extensions join the parent's load.
#[test]
fn the_walk_skips_dot_entries_and_node_modules() {
    let dir = scratch_dir();
    write(
        &dir,
        "package.json",
        r#"{"name":"acme/ext","pi":{"extensions":["./src"]}}"#,
    );
    write(&dir, "src/own.ts", "export default function () {}\n");
    write(&dir, "src/.hidden.ts", "export default function () {}\n");
    write(
        &dir,
        "src/.hiddendir/index.ts",
        "export default function () {}\n",
    );
    write(
        &dir,
        "src/node_modules/dep/index.ts",
        "export default function () {}\n",
    );

    assert_eq!(
        relative_to(&dir, package_extension_files(&dir)),
        vec!["src/own.ts".to_string()],
        "a dot directory is skipped for the same reason a dot file is: \
         `.git` and `.cache` are not extension sources"
    );
}

// ---------------------------------------------------------------------------
// Manifest handling that predates the short-circuit
// ---------------------------------------------------------------------------

/// A package with no `pi` manifest is not empty — it is **conventional**.
///
/// `collectPackageResources` (`core/package-manager.ts:2189`) falls back to
/// `<root>/<resourceType>`, so a manifest-less package contributes whatever
/// its `extensions/` directory holds. Stopping at the manifest is the one
/// remaining way a package contributes *nothing at all*, silently: install
/// succeeds, `/extensions` lists it, and no extension appears.
///
/// This test used to assert the opposite and to label it a known gap. The
/// gap is closed.
#[test]
fn a_package_without_a_pi_manifest_falls_back_to_its_conventions_directory() {
    let dir = scratch_dir();
    write(&dir, "package.json", r#"{"name":"acme/bare"}"#);
    write(&dir, "index.ts", "export default function () {}\n");
    write(&dir, "extensions/one.ts", "export default function () {}\n");
    write(&dir, "extensions/two.js", "export default function () {}\n");

    assert_eq!(
        relative_to(&dir, package_extension_files(&dir)),
        vec![
            "extensions/one.ts".to_string(),
            "extensions/two.js".to_string()
        ],
        "only the conventional directory is an extension source. The package \
         root's own `index.ts` is not one: a root that declares nothing is \
         walked, and a file at the root of `extensions/` would be — but \
         nothing asked for the package root."
    );
}

/// A package with no manifest *and* no `extensions/` directory contributes
/// nothing. This is the only remaining silent-empty shape, and it is
/// correct: there is genuinely nothing there to load.
#[test]
fn a_package_with_neither_a_manifest_nor_a_conventions_directory_is_empty() {
    let dir = scratch_dir();
    write(&dir, "package.json", r#"{"name":"acme/bare"}"#);
    write(&dir, "index.ts", "export default function () {}\n");

    assert_eq!(package_extension_files(&dir), Vec::<PathBuf>::new());
}

/// An explicit empty `pi.extensions` is not the same as an absent one.
///
/// Upstream tests truthiness (`if (entries)`), and `[]` is truthy in JS, so
/// it routes to the manifest branch and contributes nothing — it does
/// **not** fall through to the conventional directory. Reading this as
/// "no declaration" would load a directory the package explicitly said was
/// empty.
#[test]
fn an_explicitly_empty_extensions_list_does_not_fall_back() {
    let dir = scratch_dir();
    write(
        &dir,
        "package.json",
        r#"{"name":"acme/explicit","pi":{"extensions":[]}}"#,
    );
    write(&dir, "extensions/one.ts", "export default function () {}\n");

    assert_eq!(package_extension_files(&dir), Vec::<PathBuf>::new());
}

/// An entry naming something that does not exist is skipped, and the rest of
/// the manifest still loads. A manifest may cover a build that has not been
/// produced; refusing the whole package over it would be worse.
#[test]
fn an_entry_that_does_not_exist_is_skipped_and_the_rest_still_loads() {
    let dir = scratch_dir();
    write(
        &dir,
        "package.json",
        r#"{"name":"acme/ext","pi":{"extensions":["./missing.ts","./present.ts"]}}"#,
    );
    write(&dir, "present.ts", "export default function () {}\n");

    assert_eq!(
        relative_to(&dir, package_extension_files(&dir)),
        vec!["present.ts".to_string()]
    );
}
