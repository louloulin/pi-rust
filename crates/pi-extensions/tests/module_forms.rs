//! Module *syntax* the analyzer has to accept, each one a form a real
//! installed package ships.
//!
//! The corpus under `~/.pi/agent/npm/node_modules` is 13,235 JavaScript
//! files, and every construct below was a file in it that would not
//! compile. They are grouped here rather than in `relative_imports.rs`
//! because none of them is about *where* a specifier resolves — they are
//! about whether the body parses at all, and a module that fails to parse
//! never reaches resolution.
//!
//! Each test loads a real entry through the real `load()`. The observable
//! is a value the extension computed from the construct under test, so a
//! test cannot pass by the rewrite being a no-op: the module has to run.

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
    let dir = std::env::temp_dir().join(format!("pi_module_forms/{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir.canonicalize().expect("canonicalize scratch dir")
}

fn write(root: &Path, relative: &str, contents: &str) -> PathBuf {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create helper dir");
    }
    std::fs::write(&path, contents).expect("write helper");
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

/// The payload of the single entry the fixture appended.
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

// ---------------------------------------------------------------------------
// A hashbang
// ---------------------------------------------------------------------------

/// `#!/usr/bin/env node` is legal at the top of a Node *module* and a
/// `SyntaxError` at the top of a function body, which is the only thing
/// this host compiles a module into. 30 of the 13,235 installed files open
/// with one, and every one of them died with "Invalid or unexpected
/// token" — a message that names neither the cause nor the file.
#[test]
fn a_hashbang_does_not_stop_the_module_from_running() {
    rt().block_on(async {
        let dir = scratch_dir();
        let host = load_in(
            &dir,
            r#"#!/usr/bin/env node
                export default function (pi) {
                    pi.appendEntry("imported", { ran: true });
                }
            "#,
        )
        .await
        .expect("a module with a hashbang must load");

        assert_eq!(appended(&host)["ran"], serde_json::json!(true));
    });
}

// ---------------------------------------------------------------------------
// Imports without a trailing semicolon
// ---------------------------------------------------------------------------

/// The bare-import rewriter claimed the token *after* the specifier as
/// part of the statement. With a `;` that token is the semicolon and the
/// claim is right; without one it is the first token of the next
/// statement, and that statement is then never rewritten. The module dies
/// with "Cannot use import statement outside a module", on the one import
/// the author happened to leave the semicolon off.
#[test]
fn a_side_effect_import_without_a_semicolon_does_not_eat_the_next_import() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(&dir, "sink.mjs", "export const ran = [];");
        write(
            &dir,
            "first.mjs",
            r#"
                import { ran } from "./sink.mjs";
                ran.push("first");
            "#,
        );
        write(
            &dir,
            "second.mjs",
            r#"
                import { ran } from "./sink.mjs";
                ran.push("second");
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import "./first.mjs"
                import "./second.mjs";
                import { ran } from "./sink.mjs";
                export default function (pi) {
                    pi.appendEntry("imported", { ran: ran });
                }
            "#,
        )
        .await
        .expect("both side-effect imports must run");

        assert_eq!(
            appended(&host)["ran"],
            serde_json::json!(["first", "second"]),
            "the semicolonless `import \"./first.mjs\"` swallowed the import \
             after it, so `second` never ran"
        );
    });
}

/// The same off-by-one in the `from` branch. Its resume point was the
/// specifier token rather than the one after it, so a clause-bearing
/// import without a semicolon lost the statement that followed.
#[test]
fn an_import_with_a_clause_and_no_semicolon_does_not_eat_the_next_import() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(&dir, "helper.mjs", "export const VALUE = 'helper';");
        write(&dir, "sink.mjs", "export const ran = [];");
        write(
            &dir,
            "second.mjs",
            r#"
                import { ran } from "./sink.mjs";
                ran.push("second");
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import { VALUE } from "./helper.mjs"
                import "./second.mjs";
                import { ran } from "./sink.mjs";
                export default function (pi) {
                    pi.appendEntry("imported", { value: VALUE, ran: ran });
                }
            "#,
        )
        .await
        .expect("a semicolonless import with a clause must load");

        assert_eq!(appended(&host)["value"], serde_json::json!("helper"));
        assert_eq!(appended(&host)["ran"], serde_json::json!(["second"]));
    });
}

// ---------------------------------------------------------------------------
// Export names that are not identifiers
// ---------------------------------------------------------------------------

/// `async-function/require.mjs` ends with
/// `export { getAsyncFunction as 'module.exports' };` — how it publishes
/// the name Node's CommonJS interop reads. Keeping the quotes made the
/// name `'module.exports'`, which no consumer asks for, and emitted
/// `const 'module.exports' = getAsyncFunction;`, a string literal in
/// binding position.
#[test]
fn an_export_alias_spelled_as_a_string_is_published_under_that_name() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "helper.mjs",
            r#"
                export function getAsyncFunction() { return "the-function"; }
                export { getAsyncFunction as 'module.exports' };
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import * as ns from "./helper.mjs";
                export default function (pi) {
                    pi.appendEntry("imported", {
                        keys: Object.keys(ns).sort(),
                        value: ns["module.exports"](),
                    });
                }
            "#,
        )
        .await
        .expect("a string-spelled export alias must load");

        let data = appended(&host);
        assert!(
            data["keys"]
                .as_array()
                .is_some_and(|keys| keys.iter().any(|k| k == "module.exports")),
            "the alias must be published under its unquoted name, got {:?}",
            data["keys"]
        );
        assert_eq!(data["value"], serde_json::json!("the-function"));
    });
}

/// zod ships `export { _null as null }`, `export { _enum as enum }` and
/// `export { instanceOfType as instanceof }` in both its v3 and v4
/// barrels, and `@modelcontextprotocol/core` ships `as in`. All of those
/// are reserved words, so the alias `const enum = _enum;` is a
/// `SyntaxError` — and zod is a dependency of most of the ecosystem, so
/// this took down everything behind it.
#[test]
fn an_export_alias_spelled_as_a_reserved_word_is_published_under_that_name() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "helper.mjs",
            r#"
                const _null = "null-value";
                const _enum = "enum-value";
                const _in = "in-value";
                export { _null as null, _enum as enum, _in as in };
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import * as ns from "./helper.mjs";
                export default function (pi) {
                    pi.appendEntry("imported", {
                        keys: Object.keys(ns).sort(),
                        null: ns.null,
                        enum: ns.enum,
                        in: ns.in,
                    });
                }
            "#,
        )
        .await
        .expect("reserved-word export aliases must load");

        let data = appended(&host);
        assert_eq!(
            data["keys"],
            serde_json::json!(["enum", "in", "null"]),
            "every alias must be published, under the name the author wrote"
        );
        assert_eq!(data["null"], serde_json::json!("null-value"));
        assert_eq!(data["enum"], serde_json::json!("enum-value"));
        assert_eq!(data["in"], serde_json::json!("in-value"));
    });
}

// ---------------------------------------------------------------------------
// Names the wrapper is also a parameter
// ---------------------------------------------------------------------------

/// The CommonJS wrapper's `module` cannot be a parameter of a body that
/// declares `module` — `const module = …` beside a parameter called
/// `module` is a `SyntaxError`, not a shadowing. `synckit` opens with
/// `import module from 'node:module'`, which is an ordinary ESM import of
/// a Node builtin's default export, and the whole package fails to load.
#[test]
fn a_helper_that_imports_a_node_builtin_as_module_still_loads() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "helper.mjs",
            r#"
                import module from "node:module";
                export const tag = typeof module.createRequire === "function"
                    ? "createRequire"
                    : "no-createRequire";
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import { tag } from "./helper.mjs";
                export default function (pi) {
                    pi.appendEntry("imported", { tag: tag });
                }
            "#,
        )
        .await
        .expect("a helper that binds `module` to `node:module` must load");

        assert_eq!(appended(&host)["tag"], serde_json::json!("createRequire"));
    });
}

/// `pi` is this host's extension context, and the one parameter the
/// *entry* wrapper adds. An extension that declares its own `pi` at top
/// level is legal ESM and legal TypeScript, and it used to fail with
/// "Identifier 'pi' has already been declared" before the factory ever
/// ran.
#[test]
fn an_entry_that_binds_its_own_pi_still_has_its_factory_called() {
    rt().block_on(async {
        let dir = scratch_dir();
        let host = load_in(
            &dir,
            r#"
                const pi = { appendEntry: null };
                export default function (received) {
                    received.appendEntry("imported", {
                        isTheRealContext: received.appendEntry !== pi.appendEntry,
                    });
                }
            "#,
        )
        .await
        .expect("an entry that binds its own `pi` must load");

        assert_eq!(
            appended(&host)["isTheRealContext"],
            serde_json::json!(true),
            "the factory must still be called with the host's context, not \
             the body's own `pi`"
        );
    });
}

// ---------------------------------------------------------------------------
// `import.meta` inside a template interpolation
// ---------------------------------------------------------------------------

/// The mask blanked a template literal from backtick to backtick, which
/// hid the `${…}` inside it from the statement scanner. An `import.meta`
/// in there was left as written and the module died with "Cannot use
/// 'import.meta' outside a module" — a message that blames a limitation
/// rather than the template the call is sitting in. `pi-subagents` writes
/// exactly this: `` `${path.extname(fileURLToPath(import.meta.url))}` ``.
#[test]
fn import_meta_inside_a_template_interpolation_is_rewritten() {
    rt().block_on(async {
        let dir = scratch_dir();
        let host = load_in(
            &dir,
            r#"
                const here = import.meta.url;
                const name = `${here.endsWith("/index.mjs")}`;
                export default function (pi) {
                    pi.appendEntry("imported", {
                        isFileUrl: here.startsWith("file://"),
                        name: name,
                    });
                }
            "#,
        )
        .await
        .expect("`import.meta` inside `${…}` must be rewritten");

        let data = appended(&host);
        assert_eq!(data["isFileUrl"], serde_json::json!(true));
        assert_eq!(data["name"], serde_json::json!("true"));
    });
}

// ---------------------------------------------------------------------------
// Extensions that are themselves TypeScript
// ---------------------------------------------------------------------------

/// A `.ts` extension importing `.mts`, `.cts` and `.jsx` siblings.
///
/// The host refused these with "not a module this host evaluates" while
/// `ts_transpiler` transpiled all three without complaint. The cause was
/// a second, shorter copy of the extension→source-kind mapping living in
/// `host.rs` that predated those three extensions; the transpiler and
/// the loader each had their own answer to "is this file a module", and
/// the loader's answer was wrong. There is now one mapping, and this test
/// pins all three extensions against it.
///
/// `entry` is imported in every case rather than written by the test, so
/// the assertion is about resolution and transpiling, not about the test
/// having found a file.
#[test]
fn typescript_extensions_import_mts_cts_and_jsx_siblings() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(&dir, "esm.mts", "export const value: string = 'from-mts';");
        write(
            &dir,
            "common.cts",
            "export const value: string = 'from-cts';",
        );
        // No JSX *syntax* in here on purpose: the host parses `.jsx` and
        // `.tsx` and strips their types, but it has no JSX transform, so
        // an element literal is still an element literal when it reaches
        // QuickJS. That gap is recorded in `docs/EXTENSIONS.md`; what this
        // test pins is the loader accepting the extension at all, which
        // is what actually broke.
        write(&dir, "view.jsx", "export const value = 'from-jsx';");
        write(
            &dir,
            "entry.ts",
            r#"
                // NodeNext spellings: the specifier carries the emitted
                // extension, the file on disk carries the source one.
                import { value as esm } from "./esm.mjs";
                import { value as cjs } from "./common.cjs";
                // `.jsx` is the one extension NodeNext does not rewrite,
                // so it is spelled exactly as it sits on disk.
                import { value as jsx } from "./view.jsx";
                export default function (pi) {
                    pi.appendEntry("imported", { esm, cjs, jsx });
                }
            "#,
        );

        let host = load_in(
            &dir,
            &std::fs::read_to_string(dir.join("entry.ts")).unwrap(),
        )
        .await
        .expect("a `.ts` entry must import `.mts`, `.cts` and `.jsx`");

        let data = appended(&host);
        assert_eq!(data["esm"], serde_json::json!("from-mts"));
        assert_eq!(data["cjs"], serde_json::json!("from-cts"));
        assert_eq!(data["jsx"], serde_json::json!("from-jsx"));
    });
}

// ---------------------------------------------------------------------------
// An export whose name is a global
// ---------------------------------------------------------------------------

/// A module is free to bind the name of a global, and the real ecosystem
/// does: `typebox` ships `build/type/types/object.mjs` as
///
///     function _Object_(properties, options = {}) { … }
///     export { _Object_ as Object }; // Prevent Collision With Global Scope
///
/// The loader rewrites the clause to `const Object = _Object_;`. Node's
/// namespace epilogue runs outside the module's own scope, so the export
/// is only a name; this host runs the epilogue *inside* the body it wraps,
/// and every `Object.defineProperty` in it then resolved to the exported
/// factory. The module loaded and its importers got
/// `Object.defineProperty is not a function` — three `@juicesharp/*`
/// packages plus `pi-mcp-adapter`, all through `typebox`.
#[test]
fn an_export_named_after_a_global_does_not_shadow_it() {
    let runtime = rt();
    runtime.block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "object.mjs",
            r#"
                export function _Object_(properties, options = {}) {
                    return { properties: properties, options: options };
                }
                export { _Object_ as Object }; // Prevent Collision With Global Scope
            "#,
        );
        write(
            &dir,
            "index.mjs",
            r#"
                import { Object, _Object_ } from "./object.mjs";
                export default function (pi) {
                    pi.appendEntry("imported", {
                        same: Object === _Object_,
                        made: Object({ a: 1 }).properties.a,
                    });
                }
            "#,
        );

        let host = load_in(
            &dir,
            &std::fs::read_to_string(dir.join("index.mjs")).unwrap(),
        )
        .await
        .expect("an export named `Object` must not shadow the global");

        let data = appended(&host);
        assert_eq!(data["same"], true, "{data}");
        assert_eq!(data["made"], 1, "{data}");
    });
}
