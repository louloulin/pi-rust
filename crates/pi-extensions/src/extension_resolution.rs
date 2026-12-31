//! Resolving a package's **declared extension entry points** into the module
//! files the loader evaluates.
//!
//! `package.json`'s `pi.extensions` array names entry points, and an entry
//! is often a *directory* — `"extensions": ["./"]` is the common spelling
//! and is what several installed packages ship. Node resolves such a
//! directory through `package.json`'s `main` / `module` / `exports` and its
//! `index.*`, and upstream pi hands the directory to `jiti.import`, which
//! does the same. This module is that resolution, in one place, so the
//! production loader (`pi-coding-agent`'s package resources) and the npm
//! ecosystem gate (`pi-extensions`' `npm_extension_e2e`) agree on what a
//! package contributes.
//!
//! # Why it lives here
//!
//! It is pure filesystem logic with no dependency on the agent crate, and
//! the ecosystem test — which runs in this crate — cannot reach
//! `pi-coding-agent` (the dependency runs the other way). Co-locating it
//! with [`crate::package_resolver`] keeps both halves of "resolve a
//! package's files" in one crate: [`package_resolver`](crate::package_resolver)
//! resolves a *bare specifier* inside a package, and this resolves the
//! package's *own entry points*.
//!
//! # The four steps
//!
//! 1. [`read_pi_extensions`] — the `pi.extensions` array out of a
//!    `package.json` (mirrors `core/pi-manifest.ts`).
//! 2. [`package_extension_files`] — one manifest entry expanded into the
//!    files it names (`addManifestEntries` → `collectFilesFromPaths`).
//! 3. [`resolve_extension_entries`] — a directory's own entries: manifest
//!    first, then `index.ts` / `index.js`.
//! 4. [`module_file_for`] — the file an entry loads from when it names a
//!    directory, through `module` / `main` / `index.*`.

use std::fs;
use std::path::{Component, Path, PathBuf};

/// The `pi.extensions` array out of a `package.json`.
///
/// Mirrors `readPiManifest` (`core/pi-manifest.ts:17`). A missing file,
/// unreadable bytes, invalid JSON, a missing or non-object `pi` field, and
/// an `extensions` value that is not an all-string array all read the same
/// way: the package declares nothing. A manifest that cannot be read must
/// not stop the loader, so this returns `None` instead of erroring.
pub fn read_pi_extensions(package_json: &Path) -> Option<Vec<String>> {
    let bytes = fs::read(package_json).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let entries = value.get("pi")?.get("extensions")?.as_array()?;
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        out.push(entry.as_str()?.to_string());
    }
    Some(out)
}

/// What a directory declares as its extension entry points, in load order.
///
/// Mirrors `resolveExtensionEntries` (`core/extensions/loader.ts:681`):
/// the manifest first, then `index.ts`, then `index.js`. `None` means the
/// directory declares nothing and is not an extension itself — a
/// subdirectory full of helpers must not be evaluated just for existing.
pub fn resolve_extension_entries(dir: &Path) -> Option<Vec<PathBuf>> {
    let package_json = dir.join("package.json");
    if package_json.is_file() {
        if let Some(entries) = read_pi_extensions(&package_json) {
            let resolved: Vec<PathBuf> = entries
                .iter()
                .map(|entry| resolve_under(dir, entry))
                .filter(|path| path.exists())
                .collect();
            if !resolved.is_empty() {
                return Some(resolved);
            }
        }
    }
    let index_ts = dir.join("index.ts");
    if index_ts.is_file() {
        return Some(vec![index_ts]);
    }
    let index_js = dir.join("index.js");
    if index_js.is_file() {
        return Some(vec![index_js]);
    }
    None
}

/// The direct entries of a directory that is itself a manifest target.
///
/// Mirrors `collectAutoExtensionEntries` (`core/package-manager.ts:587`),
/// including the short-circuit that is easy to miss: **the directory is
/// asked what it declares before it is walked at all**, and a directory that
/// declares something is never also enumerated. Upstream:
///
/// ```ts
/// const rootEntries = resolveExtensionEntries(dir);
/// if (rootEntries) return rootEntries;
/// ```
///
/// The `@plannotator/pi-extension` package is what makes this load-bearing.
/// Its manifest says `"extensions": ["./"]` and its root holds twelve `.ts`
/// files, only one of which (`index.ts`) is an extension — the other eleven
/// are helpers it imports. Walking unconditionally evaluates all twelve, and
/// each of the eleven dies with "ESM extension must `export default` a factory
/// function". Upstream never walks: the manifest answers first.
///
/// Only reached when the directory declared nothing, so `.ts` / `.js` files
/// are entries, a subdirectory contributes what it declares, and dot
/// entries plus `node_modules` are skipped. There is no recursion past one
/// level — a package that needs it says so in its manifest.
///
/// Sorted, which upstream is not. Two extensions registering the same tool
/// name is resolved by load order, so that order has to be a property of
/// the package rather than of the filesystem.
pub fn collect_dir_entries(dir: &Path) -> Vec<PathBuf> {
    if let Some(declared) = resolve_extension_entries(dir) {
        return declared
            .iter()
            .filter_map(|entry| module_file_for(entry))
            .collect();
    }

    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = read_dir.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();

    let mut out = Vec::new();
    for path in paths {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        // Upstream's two by-name skips, in its order
        // (`collectAutoExtensionEntries`, `core/package-manager.ts:604`).
        // The three ignore files it also names are all dot entries, so this
        // one test covers them; naming them again would be a second spelling
        // of the same rule.
        if name.starts_with('.') || name == "node_modules" {
            continue;
        }
        if path.is_file() {
            if name.ends_with(".ts") || name.ends_with(".js") {
                out.push(path);
            }
        } else if path.is_dir() {
            if let Some(resolved) = resolve_extension_entries(&path) {
                out.extend(resolved.iter().filter_map(|entry| module_file_for(entry)));
            }
        }
    }
    out
}

/// The file an extension entry loads from, when the entry names a directory.
///
/// A manifest entry may name a directory — `"extensions": ["./"]` is the
/// common spelling, and it is what `@plannotator/pi-extension` ships. Upstream
/// lets those through as directories and hands them to `jiti.import`, which
/// resolves a directory the way Node resolves a `require`: `package.json`
/// `main` / `module` / `exports`, else `index`. pi-rust's loader reads a
/// file, and `SourceKind::for_path` returns `None` for a directory, so a
/// directory left in the list is dropped without a word — the package would
/// silently contribute nothing.
///
/// `@plannotator/pi-extension` declares no `main`, so this lands on
/// `index.ts`, which is the single extension upstream loads from it.
pub fn module_file_for(entry: &Path) -> Option<PathBuf> {
    if entry.is_file() {
        return Some(entry.to_path_buf());
    }
    if !entry.is_dir() {
        return None;
    }
    for field in ["module", "main"] {
        if let Some(target) = package_json_entry_field(&entry.join("package.json"), field) {
            let candidate = resolve_under(entry, &target);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    INDEX_NAMES
        .iter()
        .map(|name| entry.join(name))
        .find(|candidate| candidate.is_file())
}

const INDEX_NAMES: [&str; 5] = [
    "index.ts",
    "index.js",
    "index.mjs",
    "index.cjs",
    "index.mts",
];

/// One string field out of a `package.json`, or `None` if it is not there.
///
/// Not a general JSON reader: a manifest that is unreadable declares no
/// entry point, which is the same answer as one that names no `main`.
fn package_json_entry_field(package_json: &Path, field: &str) -> Option<String> {
    let text = fs::read_to_string(package_json).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value.get(field)?.as_str().map(str::to_string)
}

/// Every extension file an installed package contributes.
///
/// Mirrors `collectDefaultResources` → `addManifestEntries` →
/// `collectFilesFromPaths` (`core/package-manager.ts:2210,2297,2518`). A
/// manifest entry is used as written when it names a file and expanded
/// with [`collect_dir_entries`] when it names a directory. An entry that
/// does not exist is skipped: a package may ship a manifest covering a
/// build it has not produced, and refusing the whole package over it would
/// be worse than loading the rest.
///
/// **A package with no `pi.extensions` is not empty — it is conventional.**
/// `collectPackageResources` (`core/package-manager.ts:2189`) falls back to
/// `<root>/<resourceType>`, so a manifest-less package still contributes
/// everything its `extensions/` directory holds. Stopping at the manifest
/// is the one remaining way a package can contribute *nothing at all*,
/// silently: `pi install` reports success, `/extensions` lists the
/// package, and no extension appears.
///
/// An explicit `"extensions": []` is **not** this case. Upstream tests
/// truthiness, and an empty array is truthy in JS, so it routes to the
/// manifest branch and contributes nothing — which is what
/// [`read_pi_extensions`] returning `Some(vec![])` already gives us.
pub fn package_extension_files(package_root: &Path) -> Vec<PathBuf> {
    let Some(entries) = read_pi_extensions(&package_root.join("package.json")) else {
        let conventional = package_root.join("extensions");
        return if conventional.is_dir() {
            collect_dir_entries(&conventional)
        } else {
            Vec::new()
        };
    };
    let mut out = Vec::new();
    for entry in entries {
        let path = resolve_under(package_root, &entry);
        if path.is_file() {
            out.push(path);
        } else if path.is_dir() {
            out.extend(collect_dir_entries(&path));
        }
    }
    out
}

/// Join `entry` onto `base` and clean the result lexically.
///
/// Manifest entries are written with a leading `./` and, in one installed
/// package, with no `./` at all. `Path::join` keeps the `.` segments,
/// which then show up verbatim in `/extensions` listings and error
/// messages. `canonicalize` would normalize but also resolve symlinks, so
/// a path under macOS `/tmp` would be reported as `/private/tmp` — a
/// different string for the same file, which is worse for comparison than
/// a leftover `.`.
fn resolve_under(base: &Path, entry: &str) -> PathBuf {
    let joined = base.join(entry);
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(Component::ParentDir);
                }
            }
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() {
        base.to_path_buf()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("pi_ext_resolution/{name}"));
        std::fs::remove_dir_all(&path).ok();
        std::fs::create_dir_all(&path).expect("create scratch");
        path
    }

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, contents).expect("write");
    }

    #[test]
    fn a_directory_entry_resolves_to_its_index() {
        let root = scratch("dir-entry");
        write(&root.join("index.ts"), "export default () => {};");
        assert_eq!(
            module_file_for(&root),
            Some(root.join("index.ts")),
            "a directory with an index.ts resolves to it"
        );
    }

    #[test]
    fn a_directory_entry_prefers_module_then_main() {
        let root = scratch("main-entry");
        write(
            &root.join("package.json"),
            r#"{"main":"./cjs.js","module":"./esm.mjs"}"#,
        );
        write(&root.join("cjs.js"), "");
        write(&root.join("esm.mjs"), "");
        assert_eq!(module_file_for(&root), Some(root.join("esm.mjs")));

        let root2 = scratch("main-only");
        write(&root2.join("package.json"), r#"{"main":"./main.js"}"#);
        write(&root2.join("main.js"), "");
        assert_eq!(module_file_for(&root2), Some(root2.join("main.js")));
    }

    #[test]
    fn a_manifest_entry_naming_a_directory_is_expanded() {
        let root = scratch("expand");
        write(
            &root.join("package.json"),
            r#"{"pi":{"extensions":["./dist"]}}"#,
        );
        write(&root.join("dist/index.js"), "export default () => {};");
        assert_eq!(
            package_extension_files(&root),
            vec![root.join("dist/index.js")]
        );
    }

    #[test]
    fn the_root_spelling_resolves_through_the_index() {
        let root = scratch("root-spelling");
        write(
            &root.join("package.json"),
            r#"{"pi":{"extensions":["./"]}}"#,
        );
        write(&root.join("index.ts"), "export default () => {};");
        // Eleven helper files that must NOT be picked up: the manifest
        // answers first, and it names the root, which resolves to index.ts.
        write(&root.join("helper.ts"), "export const x = 1;");
        assert_eq!(package_extension_files(&root), vec![root.join("index.ts")]);
    }

    #[test]
    fn a_manifest_less_package_falls_back_to_its_extensions_dir() {
        let root = scratch("conventional");
        write(&root.join("package.json"), r#"{"name":"p"}"#);
        write(&root.join("extensions/a.ts"), "export default () => {};");
        assert_eq!(
            package_extension_files(&root),
            vec![root.join("extensions/a.ts")]
        );
    }
}
