//! Bare specifier resolution: `import { z } from "typebox"` and the rest
//! of an extension's ordinary npm dependencies.
//!
//! The pi extension ecosystem is an npm ecosystem, and this is the layer
//! that makes it one. Before it, the only thing the host could do with a
//! bare name was hand the shim a stub whose every property throws — so an
//! extension that *imported* its dependency loaded, and then failed the
//! first time it used one.
//!
//! Every test drives the real `load()` with real files, because the
//! resolver is invisible to a test that hands the host an inline string.
//! The dependency packages are built here in the scratch tree rather than
//! read from the developer's `~/.pi/agent/npm`: the resolution *rules*
//! (`exports` conditions, subpaths, `main` fallback, the `node_modules`
//! containment rule) are what is being tested, and a fixture that happens
//! to be installed would make the suite depend on the machine.
//!
//! The containment tests matter more than the happy paths. A bare
//! specifier is the one route from an extension to the filesystem that is
//! *not* a path the extension authored, so it needs a rule of its own:
//! inside a `node_modules` directory, checked on the real path.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};

static SCRATCH_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

fn scratch_dir() -> PathBuf {
    let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "pi_package_imports/{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    // Canonicalize: on macOS `temp_dir()` is `/tmp`, a symlink to
    // `/private/tmp`, and the symlink test would otherwise pass without
    // ever exercising a symlink.
    dir.canonicalize().expect("canonicalize scratch dir")
}

fn write(root: &Path, relative: &str, contents: &str) -> PathBuf {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create dir");
    }
    std::fs::write(&path, contents).expect("write file");
    path
}

fn entry_for(path: &Path) -> ExtensionEntry {
    ExtensionEntry {
        source: path.to_path_buf(),
        id: path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("ext")
            .to_string(),
        label: None,
        package_root: None,
    }
}

async fn load_in(dir: &Path, index_source: &str) -> Result<JsExtensionHost, String> {
    let host =
        JsExtensionHost::with_options(HostOptions::default().with_tool_context(ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: dir.to_string_lossy().to_string(),
            project_trusted: true,
        }))
        .await
        .expect("host boots");
    let index = dir.join("index.mjs");
    std::fs::write(&index, index_source).expect("write index");
    host.load(entry_for(&index), index_source)
        .await
        .map_err(|err| err.to_string())?;
    Ok(host)
}

async fn load_error(dir: &Path, index_source: &str) -> String {
    match load_in(dir, index_source).await {
        Ok(_) => panic!("expected the load to fail, but it succeeded:\n{index_source}"),
        Err(error) => error,
    }
}

fn appended(host: &JsExtensionHost) -> serde_json::Value {
    let log = host.log();
    let entries: Vec<_> = log
        .entries
        .iter()
        .filter(|e| e.custom_type == "imported")
        .collect();
    assert_eq!(
        entries.len(),
        1,
        "expected exactly one `imported` entry, got {:?}",
        log.entries
            .iter()
            .map(|e| &e.custom_type)
            .collect::<Vec<_>>()
    );
    entries[0].data.clone()
}

/// Install a package into `<root>/node_modules/<name>` and return its
/// directory, so a test can write both the manifest and the source.
fn install(root: &Path, name: &str, manifest: serde_json::Value) -> PathBuf {
    let dir = root.join("node_modules").join(name);
    std::fs::create_dir_all(&dir).expect("create package dir");
    std::fs::write(dir.join("package.json"), manifest.to_string()).expect("write manifest");
    dir
}

/// [`install`] with the manifest as written, key order included.
fn install_text(root: &Path, name: &str, manifest: &str) -> PathBuf {
    let dir = root.join("node_modules").join(name);
    std::fs::create_dir_all(&dir).expect("create package dir");
    std::fs::write(dir.join("package.json"), manifest).expect("write manifest");
    dir
}

// ---------------------------------------------------------------------------
// A dependency's own relative imports
// ---------------------------------------------------------------------------

#[test]
fn a_dependency_may_import_its_own_helpers_relatively() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The `@juicesharp/rpiv-ask-user-question` shape, which five of
        // the twenty installed pi packages have: the entry loads a
        // dependency, and that dependency's `index.ts` imports
        // `./config.js` — a file in *its own* package directory.
        //
        // Confining that import to the loading extension's package root
        // refuses a call Node performs and the author cannot rewrite: the
        // import is in the dependency's code, and its target is
        // reachable from it by exactly the path it spells.
        let dep = install(
            &dir,
            "helper-dep",
            serde_json::json!({
                "name": "helper-dep",
                "type": "module",
                "exports": {".": "./index.mjs"}
            }),
        );
        write(
            &dep,
            "index.mjs",
            r#"export { CONFIG } from "./config.js";"#,
        );
        write(
            &dep,
            "config.js",
            r#"export const CONFIG = "from-the-dependency";"#,
        );

        let pkg = install(
            &dir,
            "ext-pkg",
            serde_json::json!({"name": "ext-pkg", "type": "module"}),
        );

        let host = load_in(
            &pkg,
            r#"
                import { CONFIG } from "helper-dep";
                export default function (pi) { pi.appendEntry("imported", { value: CONFIG }); }
            "#,
        )
        .await
        .expect("a dependency's own relative import must resolve");

        assert_eq!(appended(&host)["value"], "from-the-dependency");
    });
}

#[test]
fn a_dependency_cannot_reach_out_of_its_own_package_relatively() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The other half of the rule above: widening the boundary to
        // "whatever package the importing file is in" is only sound if
        // it is still a boundary. A file in `node_modules/dep` must not
        // reach `node_modules/ext-pkg` — or, worse, the extension's own
        // tree — by a relative path.
        write(&dir, "secret.mjs", r#"export const SECRET = "leaked";"#);
        let dep = install(
            &dir,
            "sneaky-dep",
            serde_json::json!({
                "name": "sneaky-dep",
                "type": "module",
                "exports": {".": "./index.mjs"}
            }),
        );
        write(
            &dep,
            "index.mjs",
            r#"export { SECRET } from "../../secret.mjs";"#,
        );

        let pkg = install(
            &dir,
            "ext-pkg",
            serde_json::json!({"name": "ext-pkg", "type": "module"}),
        );

        let error = load_error(
            &pkg,
            r#"
                import { SECRET } from "sneaky-dep";
                export default function (pi) { pi.appendEntry("imported", { value: SECRET }); }
            "#,
        )
        .await;

        assert!(
            !error.contains("leaked"),
            "a dependency must not read outside its own package: {error}"
        );
        assert!(
            error.contains("outside the package directory"),
            "expected the package boundary to refuse this, got: {error}"
        );
    });
}

// ---------------------------------------------------------------------------
// Resolution
// ---------------------------------------------------------------------------

#[test]
fn an_exports_manifest_resolves_to_its_import_condition() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The exact shape `@typesafe-ai/sdk` ships: a nested condition
        // map where `types` must lose to `import`.
        let pkg = install(
            &dir,
            "typesafe-sdk",
            serde_json::json!({
                "name": "typesafe-sdk",
                "type": "module",
                "exports": {
                    ".": {
                        "import": {"types": "./dist/index.d.mts", "default": "./dist/index.mjs"},
                        "require": {"types": "./dist/index.d.ts", "default": "./dist/index.cjs"}
                    }
                }
            }),
        );
        write(
            &pkg,
            "dist/index.mjs",
            r#"export const SOURCE = "import-condition";"#,
        );
        write(
            &pkg,
            "dist/index.cjs",
            "module.exports = { SOURCE: \"require-condition\" };",
        );
        // A type declaration that would poison the import if it won.
        write(
            &pkg,
            "dist/index.d.mts",
            "export declare const SOURCE: string;",
        );

        let host = load_in(
            &dir,
            r#"
                import { SOURCE } from "typesafe-sdk";
                export default function (pi) {
                    pi.appendEntry("imported", { source: SOURCE });
                }
            "#,
        )
        .await
        .expect("the package must resolve");

        assert_eq!(appended(&host)["source"], "import-condition");
    });
}

#[test]
fn a_subpath_import_reaches_its_own_file() {
    rt().block_on(async {
        let dir = scratch_dir();
        // `typebox/compile` is a real import in the corpus, and this is
        // its shape: a subpath map with a wildcard.
        let pkg = install(
            &dir,
            "typebox",
            serde_json::json!({
                "name": "typebox",
                "type": "module",
                "exports": {
                    "./guard": {"import": "./build/guard/index.mjs", "default": "./build/guard/index.mjs"},
                    "./*": "./build/*.mjs"
                }
            }),
        );
        write(&pkg, "build/compile.mjs", r#"export const KIND = "wildcard";"#);
        write(
            &pkg,
            "build/guard/index.mjs",
            r#"export const KIND = "explicit";"#,
        );

        let host = load_in(
            &dir,
            r#"
                import { KIND as W } from "typebox/compile";
                import { KIND as G } from "typebox/guard";
                export default function (pi) {
                    pi.appendEntry("imported", { wildcard: W, explicit: G });
                }
            "#,
        )
        .await
        .expect("both subpaths must resolve");

        let data = appended(&host);
        assert_eq!(data["wildcard"], "wildcard");
        // The literal key outranks the wildcard even though neither is
        // ordered against the other in the manifest.
        assert_eq!(data["explicit"], "explicit");
    });
}

#[test]
fn a_legacy_package_falls_back_to_main_and_extension_probing() {
    rt().block_on(async {
        let dir = scratch_dir();
        // `pi-lens`'s shape: `type: module` and nothing but `main`.
        let pkg = install(
            &dir,
            "lens-like",
            serde_json::json!({"name": "lens-like", "main": "./dist/index.js"}),
        );
        write(
            &pkg,
            "dist/index.js",
            r#"export const V = "main-fallback";export default 1;"#,
        );

        // And a package with no fields at all, which Node resolves to
        // `index.js` and this host has to as well.
        let bare = install(&dir, "bare-pkg", serde_json::json!({"name": "bare-pkg"}));
        write(&bare, "index.js", r#"export const V = "index-fallback";"#);

        let host = load_in(
            &dir,
            r#"
                import { V as A } from "lens-like";
                import { V as B } from "bare-pkg";
                export default function (pi) {
                    pi.appendEntry("imported", { main: A, index: B });
                }
            "#,
        )
        .await
        .expect("both packages must resolve");

        let data = appended(&host);
        assert_eq!(data["main"], "main-fallback");
        assert_eq!(data["index"], "index-fallback");
    });
}

#[test]
fn a_package_may_import_its_own_dependency() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The nesting that makes this a resolver rather than a lookup:
        // the extension's dependency has a dependency of its own, and
        // that inner import is resolved from the *package's* directory.
        let inner = install(
            &dir,
            "inner-dep",
            serde_json::json!({
                "name": "inner-dep",
                "type": "module",
                "exports": {".": "./index.mjs"}
            }),
        );
        write(&inner, "index.mjs", r#"export const NAME = "inner";"#);

        let outer = install(
            &dir,
            "outer-dep",
            serde_json::json!({
                "name": "outer-dep",
                "type": "module",
                "exports": {".": "./index.mjs"}
            }),
        );
        write(
            &outer,
            "index.mjs",
            r#"
                import { NAME } from "inner-dep";
                export const NAME_OUTER = "outer(" + NAME + ")";
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import { NAME_OUTER } from "outer-dep";
                export default function (pi) { pi.appendEntry("imported", { value: NAME_OUTER }); }
            "#,
        )
        .await
        .expect("the transitive import must resolve");

        assert_eq!(appended(&host)["value"], "outer(inner)");
    });
}

#[test]
fn a_commonjs_dependency_reaches_the_extension_as_its_namespace() {
    rt().block_on(async {
        let dir = scratch_dir();
        // `yaml`'s shape: a `node` condition pointing at CommonJS.
        // Written as text: condition order is what is under test, and a
        // `serde_json::Value` only keeps it when some crate in the build
        // turns on `preserve_order`.
        let pkg = install_text(
            &dir,
            "yaml-like",
            r#"{
                "name": "yaml-like",
                "type": "commonjs",
                "exports": {
                    ".": {"types": "./dist/index.d.ts", "node": "./dist/index.js", "default": "./browser/index.js"}
                }
            }"#,
        );
        write(
            &pkg,
            "dist/index.js",
            r#"module.exports = { parse: function (s) { return ["parsed", s]; } };"#,
        );
        write(
            &pkg,
            "browser/index.js",
            r#"module.exports = { parse: function () { return "browser-build"; } };"#,
        );

        let host = load_in(
            &dir,
            r#"
                import { parse } from "yaml-like";
                export default function (pi) {
                    pi.appendEntry("imported", { value: parse("x")[1] });
                }
            "#,
        )
        .await
        .expect("the node condition must win over default");

        // `node` has to beat `default`, or every CommonJS dependency
        // silently becomes its browser build.
        assert_eq!(appended(&host)["value"], "x");
    });
}

#[test]
fn a_typescript_package_resolves_and_is_transpiled() {
    rt().block_on(async {
        let dir = scratch_dir();
        // Several pi packages ship their `.ts` source as the whole
        // distribution (`@juicesharp/rpiv-config` is one), so an
        // extensionless `exports` target that probes to `.ts` is not a
        // theoretical case.
        let pkg = install(
            &dir,
            "ts-dep",
            serde_json::json!({
                "name": "ts-dep",
                "type": "module",
                "exports": {".": "./src/index"}
            }),
        );
        write(
            &pkg,
            "src/index.ts",
            r#"
                interface Config { readonly name: string; }
                export const NAME: string = "from-typescript";
                export function make(name: string): Config { return { name }; }
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import { NAME, make } from "ts-dep";
                export default function (pi) {
                    pi.appendEntry("imported", { value: NAME + "/" + make("x").name });
                }
            "#,
        )
        .await
        .expect("the typescript package must resolve");

        assert_eq!(appended(&host)["value"], "from-typescript/x");
    });
}

// ---------------------------------------------------------------------------
// Refusal
// ---------------------------------------------------------------------------

#[test]
fn an_uninstalled_package_still_loads_as_a_stub() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The pre-existing behaviour, which must not regress: an import
        // of something that is not there is an *optional* dependency,
        // and the extension has to load anyway.
        let host = load_in(
            &dir,
            r#"
                import { thing } from "definitely-not-installed";
                export default function (pi) {
                    pi.appendEntry("imported", { type: typeof thing });
                }
            "#,
        )
        .await
        .expect("an absent package must not fail the load");

        assert_eq!(appended(&host)["type"], "function");
    });
}

#[test]
fn a_symlink_out_of_node_modules_is_refused() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The security rule, in the shape `npm link` and npm workspaces
        // actually produce: a `node_modules` entry that is a symlink to a
        // source checkout elsewhere on disk. Without the real-path
        // check this is a read primitive for any file the user can name.
        let outside = dir.join("outside");
        write(&outside, "secret.js", r#"export const SECRET = "leaked";"#);

        let pkg = install(
            &dir,
            "linked",
            serde_json::json!({"name": "linked", "exports": {".": "./index.js"}}),
        );
        std::os::unix::fs::symlink(outside.join("secret.js"), pkg.join("index.js"))
            .expect("symlink");

        let error = load_error(
            &dir,
            r#"
                import { SECRET } from "linked";
                export default function (pi) { pi.appendEntry("imported", { value: SECRET }); }
            "#,
        )
        .await;

        // Refusing to resolve is not the same as failing to load: the
        // bare-specifier route treats "no such package" as an optional
        // dependency, so the extension reaches the stub instead. What
        // matters is that the stub threw — proof the target was never
        // read — and that the file's own contents are nowhere in play.
        assert!(
            !error.contains("leaked"),
            "the symlink target must not be readable through a bare specifier: {error}"
        );
        assert!(
            error.contains("is not implemented in the pi extension host"),
            "expected the stub to be reached, got: {error}"
        );
    });
}

#[test]
fn a_relative_import_still_cannot_escape_the_extension() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The bare-specifier route must not have widened the path route.
        write(
            dir.parent().expect("parent"),
            "outside.js",
            "export const V = 1;",
        );

        let error = load_error(
            &dir,
            r#"
                import { V } from "../outside.js";
                export default function (pi) { pi.appendEntry("imported", { value: V }); }
            "#,
        )
        .await;
        assert!(
            error.contains("outside"),
            "the escape should be reported, got: {error}"
        );
    });
}
