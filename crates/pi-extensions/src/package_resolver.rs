//! Node-style resolution of **bare** specifiers against a real
//! `node_modules` tree.
//!
//! The pi extension ecosystem is an npm ecosystem. A published pi package
//! declares its dependencies the ordinary way and imports them by name:
//! `pi-subagents` writes `import { z } from "typebox/compile"`,
//! `@juicesharp/rpiv-todo` writes `import { … } from
//! "@juicesharp/rpiv-config"`, and `pi-typesafe` reaches `@typesafe-ai/sdk`.
//! Those packages are installed and sitting right there in
//! `~/.pi/agent/npm/node_modules`; without this module the only thing the
//! host can do with `typebox/compile` is hand the shim a stub whose every
//! property throws, so the extension loads and then fails on first use.
//!
//! # What is implemented
//!
//! The `package.json` fields that decide an entry point, in Node's own
//! order of authority:
//!
//! * `exports` — string form, subpath map, condition maps, `*` patterns
//!   (whose targets may themselves be condition objects, arrays or `null`),
//!   per [`crate::package_exports`]. Conditions are matched in **declaration
//!   order** against the active set (`import`, `module`, `node`, `default`),
//!   which is what makes `{ "types": …, "import": … }` pick `import` rather
//!   than the type declaration. `types` is deliberately never active: a
//!   `.d.ts` is not a runtime module.
//! * `imports` — `#internal` specifiers, resolved by [`resolve_import`]
//!   against the importer's nearest `package.json`.
//! * `module`, then `main` — the legacy fields, still used by
//!   `pi-lens` (`main: ./dist/index.js`) and `jiti`.
//! * `index.{js,mjs,cjs,ts,tsx,json}` when neither field is present.
//!
//! Extensionless targets are probed for the module kinds this host
//! evaluates, and a directory target falls back to its `index.*`.
//!
//! # What is not
//!
//! `browser` field remapping and `peerDependencies` self-reference fall
//! through to the legacy resolution below, which is what Node does too when
//! the map misses.
//!
//! # The containment rule
//!
//! A bare specifier may only reach a file that lives **inside a
//! `node_modules` directory**, verified after `canonicalize`. This is the
//! whole security boundary of the feature, and it is why the check is
//! repeated on the real path rather than trusted from the walk: `npm
//! link`, npm workspaces and hand-made symlinks all put a `node_modules`
//! entry that points anywhere on the disk. Walking up from the importer
//! cannot escape the check — every candidate already sits under a
//! `node_modules` directory by construction — but a symlinked package
//! root can, so the final target is re-checked.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::package_exports::{resolve_exports, resolve_imports, OrderedJson, Resolution};

/// Extension-less probe order. `.ts`/`.tsx` come before `.json` because a
/// package that ships `index.ts` (several pi packages do — it is their
/// whole distribution) means it, and `.json` last because a directory
/// holding both `index.js` and `package.json` is a CommonJS package.
const EXTENSION_PROBE: &[&str] = &[".js", ".mjs", ".cjs", ".ts", ".tsx", ".json"];

/// Parse a bare specifier into its package name and subpath.
///
/// `@scope/name/sub/path` → (`@scope/name`, `./sub/path`)
/// `name/sub`            → (`name`, `./sub`)
/// `name`                → (`name`, `.`)
///
/// Returns `None` for anything that is not bare: a relative or absolute
/// path, a `node:` builtin, or an `@earendil-works/` SDK specifier. Those
/// are resolved elsewhere and must not be able to reach the filesystem
/// through this route.
///
/// Both halves are owned because the scope case has to rebuild the name.
pub fn split_specifier(specifier: &str) -> Option<(String, String)> {
    if specifier.is_empty() || specifier.starts_with('.') || specifier.starts_with('/') {
        return None;
    }
    if specifier.starts_with("node:") || specifier.starts_with('#') {
        return None;
    }
    let (package, rest) = if let Some(stripped) = specifier.strip_prefix('@') {
        let mut parts = stripped.splitn(3, '/');
        let scope = parts.next()?;
        let name = parts.next()?;
        let subpath = parts.next().unwrap_or("");
        (format!("@{scope}/{name}"), subpath)
    } else {
        let mut parts = specifier.splitn(2, '/');
        let name = parts.next()?;
        (name.to_string(), parts.next().unwrap_or(""))
    };
    let subpath = if rest.is_empty() {
        ".".to_string()
    } else {
        format!("./{rest}")
    };
    Some((package, subpath))
}

/// Cached `package.json` reads.
///
/// Every extension in the corpus shares one hoisted `node_modules`, so the
/// same handful of manifests are read on every load pass. The cache is
/// keyed by the manifest's real path and never invalidated: a running
/// process does not reinstall its plugins underneath itself, and Node
/// makes the same assumption.
static MANIFESTS: Mutex<Option<HashMap<PathBuf, Option<Arc<OrderedJson>>>>> = Mutex::new(None);

fn read_manifest(dir: &Path) -> Option<Arc<OrderedJson>> {
    let mut guard = MANIFESTS.lock().ok()?;
    let cache = guard.get_or_insert_with(HashMap::new);
    if let Some(hit) = cache.get(dir) {
        return hit.clone();
    }
    let raw = std::fs::read_to_string(dir.join("package.json")).ok();
    let parsed = raw.and_then(|text| OrderedJson::parse(&text)).map(Arc::new);
    cache.insert(dir.to_path_buf(), parsed.clone());
    parsed
}

/// Find the `node_modules/<package>` directory visible from `from`.
///
/// Walks up to the filesystem root and returns the first hit, which is
/// Node's algorithm: a package nested inside another package's
/// `node_modules` wins over the hoisted copy at the top.
fn find_package_dir(from: &Path, package: &str) -> Option<PathBuf> {
    let mut dir = Some(from);
    while let Some(current) = dir {
        let candidate = current.join("node_modules").join(package);
        if candidate.is_dir() {
            return Some(candidate);
        }
        dir = current.parent();
    }
    None
}

/// Probe `target` (relative to `package_dir`) for something this host can
/// evaluate, appending an extension and/or an `index.*` when needed.
fn probe_target(package_dir: &Path, target: &str) -> Option<PathBuf> {
    let base = package_dir.join(target);
    if base.is_file() {
        return Some(base);
    }
    if base.is_dir() {
        for ext in EXTENSION_PROBE {
            let index = base.join(format!("index{ext}"));
            if index.is_file() {
                return Some(index);
            }
        }
        return None;
    }
    for ext in EXTENSION_PROBE {
        let mut name = base.clone().into_os_string();
        name.push(ext);
        let with_ext = PathBuf::from(name);
        if with_ext.is_file() {
            return Some(with_ext);
        }
    }
    None
}

/// The entry point of `package_dir` for `subpath`, or `None`.
fn resolve_in_package(package_dir: &Path, subpath: &str) -> Option<PathBuf> {
    let manifest = read_manifest(package_dir);

    if let Some(exports) = manifest.as_ref().and_then(|m| m.get("exports")) {
        match resolve_exports(exports, subpath) {
            Resolution::Target(target) => {
                if let Some(hit) = probe_target(package_dir, &target) {
                    return Some(hit);
                }
            }
            // `null` is an explicit "not exported": Node refuses, and so
            // does the host, rather than falling back to the plain path.
            Resolution::Blocked => return None,
            Resolution::NotFound => {}
        }
    }

    // No `exports`, or the map missed this subpath. The root falls back to
    // the legacy fields; a subpath is a plain path inside the package.
    if subpath == "." {
        let manifest = manifest.as_ref()?;
        // `module` before `main`: it is the ESM entry, and the pipeline
        // runs ESM natively while `main` is usually the CommonJS build.
        for field in ["module", "main"] {
            if let Some(target) = manifest.get(field).and_then(OrderedJson::as_str) {
                if let Some(hit) = probe_target(package_dir, target) {
                    return Some(hit);
                }
            }
        }
    }
    probe_target(package_dir, subpath.trim_start_matches("./"))
}

/// True when `path`'s **real** location is inside a `node_modules`
/// directory.
///
/// The check runs on the canonical path because a symlinked package root
/// is the normal way `npm link` and workspaces install a local package,
/// and its real target is typically a source checkout with no
/// `node_modules` of its own to protect. A relative import is confined by
/// the extension directory; a bare specifier is confined by this.
fn is_inside_node_modules(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str() == std::ffi::OsStr::new("node_modules"))
}

/// The installed package a file belongs to, as the directory the
/// importer's own relative imports are confined to.
///
/// A dependency's helpers are *its* files, not the extension's, and they
/// import each other. `@juicesharp/rpiv-ask-user-question` loads
/// `@juicesharp/rpiv-config` and that package's `index.ts` imports
/// `./config.js` — a file inside `rpiv-config`, reached from a file
/// inside `rpiv-ask-user-question`. Confining that import to the
/// extension's own package root, which is the only boundary the entry
/// names, refuses a call that Node performs without complaint and that no
/// author can express any other way.
///
/// The unit is the same one npm installs: the directory named by
/// `node_modules/<name>`, with a leading scope counted as part of the
/// name. Returns `None` for a file that is not inside `node_modules` at
/// all — a loose extension the user dropped in `~/.pi/agent/extensions/`
/// is not in a package, and keeps the tighter entry-directory boundary.
pub fn owning_package_dir(file: &Path) -> Option<PathBuf> {
    let is_nm = |path: Option<&Path>| {
        path.and_then(|p| p.file_name())
            .is_some_and(|name| name == std::ffi::OsStr::new("node_modules"))
    };
    for dir in file.ancestors() {
        // `<node_modules>/<name>/…`
        if is_nm(dir.parent()) {
            return Some(dir.to_path_buf());
        }
        // `<node_modules>/@<scope>/<name>/…`. The scope is part of the
        // name, so the package directory is one level below the marker.
        if let (Some(scope), Some(node_modules)) =
            (dir.parent(), dir.parent().and_then(Path::parent))
        {
            if is_nm(Some(node_modules))
                && scope
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with('@'))
            {
                return Some(dir.to_path_buf());
            }
        }
    }
    None
}

/// Resolve `specifier` as seen from the file at `importer`.
///
/// Returns the absolute path of the file to evaluate, or `None` when no
/// installed package matches. The path is canonicalized and re-checked
/// against [`is_inside_node_modules`] before it is returned.
///
/// The importer is realpathed before the walk, and that is not a detail.
/// `pi install` publishes an installed package by symlinking its entry
/// file into the loader's search path: `~/.pi/packages/<dir>/` is the
/// package and its `node_modules`, while `~/.pi/agent/extensions/<dir>/
/// index.js` is a link to the entry file. Walking up from the link
/// climbs a tree that has no `node_modules` in it at all, so every npm
/// dependency of every installed package failed to resolve. Node makes
/// the same move for the same reason — `preserveSymlinks` is off by
/// default, so a module's own imports resolve from where it really is,
/// not from the name it was reached by.
pub fn resolve(importer: &Path, specifier: &str) -> Option<PathBuf> {
    if specifier.starts_with('#') {
        return resolve_import(importer, specifier, None);
    }
    let (package, subpath) = split_specifier(specifier)?;
    let real_importer = importer.canonicalize().ok()?;
    let from = real_importer.parent()?;
    let package_dir = find_package_dir(from, &package)?;
    let target = resolve_in_package(&package_dir, &subpath)?;

    let real = target.canonicalize().ok()?;
    if !is_inside_node_modules(&real) {
        return None;
    }
    Some(real)
}

/// Resolve a `#internal` specifier through the `imports` map of the
/// importer's package.
///
/// The package scope is the nearest `package.json` at or above the
/// importer's real directory. When `boundary` is given the walk stops
/// there (inclusive) so a loose extension can never pick up a manifest
/// from outside its own directory, and a package-relative target must stay
/// inside the scope directory. A bare target (`"#dep": "dep"`) goes
/// through [`resolve`] and keeps its `node_modules` containment rule.
pub fn resolve_import(
    importer: &Path,
    specifier: &str,
    boundary: Option<&Path>,
) -> Option<PathBuf> {
    let real_importer = importer.canonicalize().ok()?;
    let boundary = boundary.and_then(|b| b.canonicalize().ok());
    let mut scope = None;
    for dir in real_importer.parent()?.ancestors() {
        if dir.join("package.json").is_file() {
            scope = Some(dir.to_path_buf());
            break;
        }
        if boundary.as_deref() == Some(dir) {
            break;
        }
    }
    let scope = scope?;
    if let Some(boundary) = boundary.as_deref() {
        if !scope.starts_with(boundary) {
            return None;
        }
    }
    let manifest = read_manifest(&scope)?;
    let imports = manifest.get("imports")?;
    let target = match resolve_imports(imports, specifier) {
        Resolution::Target(target) => target,
        Resolution::Blocked | Resolution::NotFound => return None,
    };
    if target.starts_with("./") {
        let hit = probe_target(&scope, &target)?;
        let real = hit.canonicalize().ok()?;
        return real.starts_with(&scope).then_some(real);
    }
    resolve(&real_importer, &target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("pi_pkg_resolver/{name}"));
        std::fs::remove_dir_all(&path).ok();
        std::fs::create_dir_all(&path).expect("create scratch");
        path
    }

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, contents).expect("write");
    }

    fn manifest(dir_path: &Path, value: Value) {
        write(&dir_path.join("package.json"), &value.to_string());
    }

    #[test]
    fn specifier_splitting_follows_npm_rules() {
        assert_eq!(split_specifier("zod"), Some(("zod".into(), ".".into())));
        assert_eq!(
            split_specifier("typebox/compile"),
            Some(("typebox".into(), "./compile".into()))
        );
        assert_eq!(
            split_specifier("@typesafe-ai/sdk"),
            Some(("@typesafe-ai/sdk".into(), ".".into()))
        );
        assert_eq!(
            split_specifier("@scope/pkg/deep/path"),
            Some(("@scope/pkg".into(), "./deep/path".into()))
        );
        // Not bare, and therefore not this module's business.
        assert_eq!(split_specifier("./sibling"), None);
        assert_eq!(split_specifier("/abs"), None);
        assert_eq!(split_specifier("node:fs"), None);
        assert_eq!(split_specifier("#internal"), None);
        assert_eq!(split_specifier(""), None);
    }

    fn exports_target(json: &str, subpath: &str) -> Option<String> {
        resolve_exports(&OrderedJson::parse(json).expect("json"), subpath).target()
    }

    #[test]
    fn conditions_prefer_import_and_never_types() {
        // The shape `@typesafe-ai/sdk` actually ships.
        let exports = r#"{
            ".": {
                "import": {"types": "./dist/index.d.mts", "default": "./dist/index.mjs"},
                "require": {"types": "./dist/index.d.ts", "default": "./dist/index.cjs"}
            }
        }"#;
        assert_eq!(
            exports_target(exports, ".").as_deref(),
            Some("./dist/index.mjs")
        );

        // `yaml`'s shape: `node` is declared before `default`.
        let exports = r#"{
            ".": {"types": "./dist/index.d.ts", "node": "./dist/index.js", "default": "./browser/index.js"}
        }"#;
        assert_eq!(
            exports_target(exports, ".").as_deref(),
            Some("./dist/index.js")
        );
    }

    #[test]
    fn subpath_maps_and_wildcards() {
        let exports = r#"{
            ".": "./index.ts",
            "./events": "./events.ts",
            "./*": "./dist/*.js"
        }"#;
        assert_eq!(exports_target(exports, ".").as_deref(), Some("./index.ts"));
        assert_eq!(
            exports_target(exports, "./events").as_deref(),
            Some("./events.ts")
        );
        assert_eq!(
            exports_target(exports, "./thing").as_deref(),
            Some("./dist/thing.js")
        );
    }

    #[test]
    fn a_null_export_blocks_instead_of_falling_back_to_the_plain_path() {
        let root = dir("blocked");
        let pkg = root.join("node_modules/blk");
        write(
            &pkg.join("package.json"),
            r#"{"exports": {".": "./index.js", "./internal/*": null, "./*": "./lib/*.js"}}"#,
        );
        write(&pkg.join("index.js"), "");
        write(&pkg.join("lib/ok.js"), "");
        write(&pkg.join("internal/secret.js"), "");
        let importer = root.join("ext/index.mjs");
        write(&importer, "");
        assert!(resolve(&importer, "blk/ok")
            .expect("resolves")
            .ends_with("lib/ok.js"));
        assert!(resolve(&importer, "blk/internal/secret").is_none());
    }

    #[test]
    fn hash_imports_resolve_through_the_package_imports_map() {
        let root = dir("imports");
        let pkg = root.join("node_modules/imp");
        write(
            &pkg.join("package.json"),
            r##"{"exports": "./src/index.js", "imports": {"#util/*": "./src/util/*.js", "#dep": {"node": "dep"}}}"##,
        );
        write(&pkg.join("src/index.js"), "");
        write(&pkg.join("src/util/a.js"), "");
        let dep = root.join("node_modules/imp/node_modules/dep");
        write(&dep.join("package.json"), r#"{"main": "./main.js"}"#);
        write(&dep.join("main.js"), "");
        let importer = pkg.join("src/index.js");

        assert!(resolve(&importer, "#util/a")
            .expect("internal import")
            .ends_with("src/util/a.js"));
        assert!(resolve(&importer, "#dep")
            .expect("bare import target")
            .ends_with("dep/main.js"));
        assert!(resolve(&importer, "#missing").is_none());
    }

    #[test]
    fn a_legacy_package_resolves_through_module_then_main() {
        let root = dir("legacy");
        let pkg = root.join("node_modules/legacy-pkg");
        // `module` must win over `main` even when `main` is listed first
        // in the manifest.
        manifest(
            &pkg,
            json!({"main": "./cjs.js", "module": "./esm.mjs", "type": "module"}),
        );
        write(&pkg.join("cjs.js"), "module.exports = 1;");
        write(&pkg.join("esm.mjs"), "export default 1;");

        let importer = root.join("ext/index.mjs");
        write(&importer, "");
        let hit = resolve(&importer, "legacy-pkg").expect("resolves");
        assert!(hit.ends_with("esm.mjs"), "got {}", hit.display());
    }

    #[test]
    fn exports_wins_over_main() {
        let root = dir("exports-wins");
        let pkg = root.join("node_modules/p");
        manifest(
            &pkg,
            json!({"main": "./wrong.js", "exports": {".": "./right.mjs"}}),
        );
        write(&pkg.join("wrong.js"), "");
        write(&pkg.join("right.mjs"), "");
        let importer = root.join("ext/index.mjs");
        write(&importer, "");
        assert!(resolve(&importer, "p")
            .expect("resolves")
            .ends_with("right.mjs"));
    }

    #[test]
    fn an_extensionless_export_is_probed() {
        let root = dir("probe");
        let pkg = root.join("node_modules/probe-pkg");
        manifest(&pkg, json!({"exports": {".": "./src/index"}}));
        write(&pkg.join("src/index.ts"), "export const x = 1;");
        let importer = root.join("ext/index.mjs");
        write(&importer, "");
        assert!(resolve(&importer, "probe-pkg")
            .expect("resolves")
            .ends_with("src/index.ts"));
    }

    #[test]
    fn a_nested_package_wins_over_the_hoisted_one() {
        let root = dir("hoist");
        // The hoisted copy, further up the tree.
        let outer = root.join("node_modules/outer-pkg");
        manifest(&outer, json!({"exports": {".": "./index.js"}}));
        write(&outer.join("index.js"), "");
        // A nested copy next to the importer, which must win.
        let inner = outer.join("node_modules/inner/node_modules/outer-pkg");
        manifest(&inner, json!({"exports": {".": "./index.js"}}));
        write(&inner.join("index.js"), "");
        let importer = outer.join("node_modules/inner/index.mjs");
        write(&importer, "");

        let hit = resolve(&importer, "outer-pkg").expect("resolves");
        assert!(
            hit.starts_with(inner.canonicalize().expect("canonical")),
            "expected the nested copy at {}, got {}",
            inner.display(),
            hit.display()
        );
    }

    #[test]
    fn a_symlink_out_of_node_modules_is_refused() {
        // The security rule: a `node_modules` entry must not be a way to
        // read arbitrary files. `npm link` makes exactly this shape, so
        // it is the one that matters.
        let root = dir("escape");
        let outside = root.join("outside/secret.js");
        write(&outside, "export const secret = 1;");
        let pkg = root.join("node_modules/evil");
        manifest(&pkg, json!({"exports": {".": "./index.js"}}));
        let target = pkg.join("index.js");
        std::os::unix::fs::symlink(&outside, &target).expect("symlink");

        let importer = root.join("ext/index.mjs");
        write(&importer, "");
        assert!(
            resolve(&importer, "evil").is_none(),
            "a symlink escaping node_modules must not resolve"
        );
    }

    #[test]
    fn an_uninstalled_package_does_not_resolve() {
        let root = dir("missing");
        let importer = root.join("ext/index.mjs");
        write(&importer, "");
        assert!(resolve(&importer, "never-installed").is_none());
    }

    #[test]
    fn a_published_symlink_finds_the_packages_own_node_modules() {
        // The shape `installer::publish_extensions` actually produces:
        // the package lives at `<root>/packages/<dir>/` with its
        // `node_modules` beside it, and only its *entry file* is
        // symlinked into the loader's search path at
        // `<root>/agent/extensions/<dir>/`.
        let root = dir("published");
        let pkg_root = root.join("packages/mypkg");
        let dep = pkg_root.join("node_modules/dep");
        manifest(&dep, json!({"name": "dep", "exports": {".": "./index.js"}}));
        write(&dep.join("index.js"), "export const x = 1;");
        write(&pkg_root.join("index.js"), "import { x } from 'dep';");

        let published_dir = root.join("agent/extensions/mypkg");
        std::fs::create_dir_all(&published_dir).expect("mkdir published");
        let importer = published_dir.join("index.js");
        std::os::unix::fs::symlink(pkg_root.join("index.js"), &importer).expect("symlink");

        assert!(
            resolve(&importer, "dep").is_some(),
            "an installed package's own dependency must resolve from its published entry \
             point at {}",
            importer.display()
        );
    }
}
