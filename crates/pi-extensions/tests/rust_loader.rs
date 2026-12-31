//! The Rust ESM loader: `import.meta.url`, relative imports, and the
//! CommonJS interop a real module body needs.
//!
//! These drive the real `JsExtensionHost`, so what they prove is not that
//! a resolver function returns the right string — `runtime::loader`'s own
//! unit tests do that — but that QuickJS's module system accepts the body
//! the loader produced and that the values it produces are the ones the
//! extension computed.
//!
//! The observable is always a value the extension derived from the
//! construct under test, so a test cannot pass by the loader being a
//! no-op.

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
    let dir = std::env::temp_dir().join(format!("pi_rust_loader/{}-{unique}", std::process::id()));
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

/// The payload the fixture appended under the `probe` entry type.
///
/// `appendEntry` is the observable rather than a registered tool's
/// `details`: the extension computes the value at load time, so the test
/// does not depend on the host ever executing a tool.
fn probe(host: &JsExtensionHost) -> serde_json::Value {
    let log = host.log();
    let entries: Vec<_> = log
        .entries
        .iter()
        .filter(|entry| entry.custom_type == "probe")
        .collect();
    assert_eq!(
        entries.len(),
        1,
        "expected exactly one `probe` entry, got {:?}",
        log.entries
            .iter()
            .map(|entry| &entry.custom_type)
            .collect::<Vec<_>>()
    );
    entries[0].data.clone()
}

/// `import.meta.url` is assigned by the loader, so the idiom every bundled
/// upstream extension opens with — `dirname(fileURLToPath(import.meta.url))`
/// — is an ordinary expression instead of a `TypeError` on `undefined`.
#[test]
fn import_meta_url_points_at_the_extension_file() {
    let dir = scratch_dir();
    let _ = write(&dir, "index.mjs", "export default function (pi) {}");
    let host = rt()
        .block_on(load_in(
            &dir,
            r#"
            import { fileURLToPath } from "node:url";
            import { dirname, basename } from "node:path";

            export default function (pi) {
                const here = fileURLToPath(import.meta.url);
                pi.appendEntry("probe", {
                    basename: basename(here),
                    dirname: dirname(here),
                    isFileUrl: import.meta.url.startsWith("file://"),
                });
            }
        "#,
        ))
        .expect("extension loads");

    let details = probe(&host);
    assert_eq!(details["basename"], "index.mjs");
    assert_eq!(details["isFileUrl"], true);
    let expected_dir = dir.to_string_lossy().to_string();
    assert_eq!(details["dirname"], expected_dir);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A relative import of a real file, resolved and evaluated by the engine.
///
/// This is the case the shim's rewriter existed for. It is also the case
/// where a *live binding* matters: the helper reassigns its `let` after
/// the import, and reading through the binding has to see the new value.
#[test]
fn a_relative_import_resolves_and_reads_through_its_binding() {
    let dir = scratch_dir();
    write(
        &dir,
        "helper.mjs",
        r#"
            export let counter = 1;
            export function bump() { counter += 1; return counter; }
        "#,
    );

    let host = rt()
        .block_on(load_in(
            &dir,
            r#"
            import { counter, bump } from "./helper.mjs";

            export default function (pi) {
                const before = counter;
                bump();
                pi.appendEntry("probe", { before, after: counter });
            }
        "#,
        ))
        .expect("extension loads");

    let details = probe(&host);
    // A destructuring snapshot would have left `after` at 1.
    assert_eq!(details["before"], 1);
    assert_eq!(details["after"], 2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A CommonJS helper, imported by name from an ES module.
///
/// The helper's `module.exports` is a *value* in CommonJS and a namespace
/// member in ESM, so the transform has to re-export the object's keys
/// after the body runs. A named import is the observable.
#[test]
fn a_commonjs_helper_exposes_its_named_exports() {
    let dir = scratch_dir();
    write(
        &dir,
        "legacy.cjs",
        r#"
            function parse(text) { return String(text).toUpperCase(); }
            const VERSION = "1.2.3";
            module.exports = { parse, VERSION };
        "#,
    );

    let host = rt()
        .block_on(load_in(
            &dir,
            r#"
            import { parse, VERSION } from "./legacy.cjs";

            export default function (pi) {
                pi.appendEntry("probe", { parsed: parse("hello"), version: VERSION });
            }
        "#,
        ))
        .expect("extension loads");

    let details = probe(&host);
    assert_eq!(details["parsed"], "HELLO");
    assert_eq!(details["version"], "1.2.3");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `require(...)` inside a CommonJS file is turned into a static import and
/// a local `require` that performs Node's `default` interop.
///
/// The check is the *value*: `require("./legacy.cjs")` must hand back the
/// exports object (callable as `parse`), not the module namespace, which is
/// the difference that breaks `graceful-fs`'s `clone(fs)`.
#[test]
fn commonjs_require_returns_the_exports_object_not_the_namespace() {
    let dir = scratch_dir();
    write(
        &dir,
        "legacy.cjs",
        r#"
            const path = require("node:path");
            function parse(text) { return path.basename(String(text)); }
            exports.parse = parse;
        "#,
    );

    let host = rt()
        .block_on(load_in(
            &dir,
            r#"
            import { parse } from "./legacy.cjs";

            export default function (pi) {
                pi.appendEntry("probe", { parsed: parse("/a/b/c.txt") });
            }
        "#,
        ))
        .expect("extension loads");

    let details = probe(&host);
    assert_eq!(details["parsed"], "c.txt");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `__dirname` and `__filename` in a CommonJS body are derived from the
/// module's own URL rather than left undefined.
#[test]
fn commonjs_dirname_and_filename_come_from_the_module_url() {
    let dir = scratch_dir();
    write(
        &dir,
        "legacy.cjs",
        r#"
            module.exports = { dir: __dirname, file: __filename };
        "#,
    );

    let host = rt()
        .block_on(load_in(
            &dir,
            r#"
            import legacy from "./legacy.cjs";

            export default function (pi) {
                pi.appendEntry("probe", { dir: legacy.dir, file: legacy.file });
            }
        "#,
        ))
        .expect("extension loads");

    let details = probe(&host);
    let expected_dir = dir.to_string_lossy().to_string();
    assert_eq!(details["dir"], expected_dir);
    assert_eq!(details["file"], format!("{expected_dir}/legacy.cjs"));
    let _ = std::fs::remove_dir_all(&dir);
}
