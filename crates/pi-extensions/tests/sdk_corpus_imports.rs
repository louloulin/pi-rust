//! The SDK export gate, measured against the **installed** extension
//! corpus rather than the 79 upstream examples.
//!
//! `tests/sdk_modules.rs` already has a gate of this shape, and it is
//! the reason fourteen link-time failures sat in the tree unnoticed: it
//! scans `packages/coding-agent/examples/extensions`, and **not one of
//! the 79 example files imports any of the fourteen names that are
//! missing**. The gate was green and the surface was broken, because the
//! corpus it measured was two orders of magnitude smaller than the corpus
//! that ships.
//!
//! So this suite reads the real thing — `~/.pi/agent/npm/node_modules`,
//! ~12k source files across 299 installed packages — and asks the shim
//! about every **value-position** name the linker will actually see. The
//! extraction is [`pi_extensions::runtime::typed_import_names_for`], the
//! same function `check_virtual_imports` uses, so the two cannot drift:
//! a name this test calls implemented is a name the linker lets through.
//!
//! The corpus is machine-local, so the suite **skips** (with a note, not
//! a failure) when it is absent. A checkout without the corpus still
//! runs; a checkout with it cannot go quiet.
//!
//! The two halves of the assertion are the point:
//!
//! * an unknown name fails, naming the files that import it, so a gap
//!   cannot be discovered by a user instead of by a build;
//! * a [`PENDING`] name that has *landed* also fails, naming the plan
//!   row to close. That second half is what keeps the list from
//!   becoming a graveyard: an entry that stops describing a real gap is
//!   as wrong as a gap that was never written down.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use pi_extensions::runtime::typed_import_names_for;
use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::json;

/// SDK names the installed corpus imports and this build cannot answer.
///
/// Each row is `(specifier, name, why)`. The `why` has to name the
/// missing piece, not the symptom — "the widget does not render" tells a
/// future reader nothing, "there is no session store in the extension
/// host" tells them what to build.
const PENDING: &[(&str, &str, &str)] = &[
    // `Agent` used to sit here as the largest row in the list. It landed with
    // `crates/pi-extensions/src/sdk_agent.rs` plus the `class Agent` driver at
    // `runtime/prelude.mjs:6708`, which is the port of
    // `packages/agent/src/agent.ts` onto `pi_agent_core::Agent` running on a
    // tokio task — `pi-subagents`' watchdog and `pi-background-tasks` construct
    // one, and both now link. The row is removed rather than reworded so the
    // table cannot drift back into describing a gap that is gone.
    //
    // `SessionManager` and `buildSessionContext` left the same way: the shim now
    // ports upstream's `SessionManager` whole (the entry tree over a JSONL file,
    // no host state involved), which is what let `pi-subagents` load at all —
    // a static `import { SessionManager }` in its fork path had been failing the
    // whole package at link time. What remains missing from the session stack is
    // the model runtime, which is `createAgentSession` below.
    //
    // `SettingsManager` landed next, as a whole-JS port beside `SessionManager`
    // for the same reason: two JSON files, a deep merge and a per-field write
    // journal are all `node:fs` work with no host state, so the port needs no
    // new `host_*` op. It was a link-time blocker for `pi-goal-x`, whose
    // `goal-auditor.ts` statically imports the name to build its auditor session.
    //
    // `ModelRegistry` then left as the class form of the facade
    // `ctx.modelRegistry` already was — `makeModelRegistry()` reads the host's
    // one process-global catalog, and the class only gives that same object a
    // prototype so a static `import { ModelRegistry }` links. Its `runtime`
    // stays absent on purpose: this host has no per-session catalog, and the
    // registry the real caller passes already has none either (see the note
    // above `class ModelRegistry` in `runtime/prelude.mjs`).
    //
    // `createExtensionRuntime`, `DefaultPackageManager` and
    // `DefaultResourceLoader` left together as the resource stack. The first is
    // a whole-JS port — pre-bind it is a set of throwing action stubs plus the
    // live pieces an extension may touch during load, and it carries no host
    // state. The other two are ports bounded at the host boundary: the package
    // manager resolves and lists read-only (installing shells out to npm/git,
    // which the host owns) and the resource loader returns the empty extension
    // set for the `noExtensions` case a nested workflow child uses, naming a
    // gap when an extension set would be non-empty because the host loads
    // extensions in Rust. They were the link-time blockers for
    // `@quintinshaw/pi-dynamic-workflows`, whose `buildSharedResourceLoader`
    // constructs one of each.
    //
    // `AgentSession` and `createAgentSession` then closed the session stack,
    // and with it the last two rows this file ever carried. The session is a
    // whole-JS port over the already-bridged halves — the entry tree is
    // `SessionManager`, the model loop is `class Agent` over
    // `pi_agent_core::Agent`, and the tools are the same `host_builtin_tool`
    // bridge — so it needed no new `host_*` import. What it does *not* port
    // is named in the section header above `class AgentSession` in
    // `runtime/prelude.mjs`: auto-compaction, branch summarisation,
    // retry-on-error around a turn, and a system prompt rebuilt from skills
    // and context files. Those are the host's, not a nested session's.
    //
    // Keeping an empty list would be the honest end state: the gate below
    // skips itself when `PENDING` is empty, and re-adding a row for a name
    // that links would only make the table describe a gap that is gone.
];

/// The specifier scope: pi's own SDK packages, which ship as virtual
/// modules and therefore fail at link time rather than degrading.
const SDK_SCOPE: &str = "@earendil-works/";

fn corpus_root() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("PI_EXTENSION_CORPUS") {
        let path = PathBuf::from(dir);
        return path.is_dir().then_some(path);
    }
    let home = std::env::var("HOME").ok()?;
    let path = Path::new(&home).join(".pi/agent/npm/node_modules");
    path.is_dir().then_some(path)
}

/// Every source file the corpus is read from.
///
/// A package's *own* `node_modules` is skipped: those are its
/// dependencies, not the extension, and a transitive `import … from
/// "@earendil-works/…"` is that dependency's business. The top-level
/// corpus root is not skipped, because that is the set of installed
/// extensions.
fn corpus_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|name| name == "node_modules") && path != root {
                    continue;
                }
                stack.push(path);
            } else if is_corpus_source(&path) {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Whether a path is read as an extension's source.
///
/// `.d.ts` is excluded for the reason `scripts/extension_ecosystem_coverage.py`
/// gives: a declaration file is a type surface, not a module the engine
/// loads, and a name that only appears there is not something an
/// extension calls at run time. `jiti/lib/types.d.ts` alone would
/// otherwise contribute `virtualModules`, `tryNative` and `moduleCache`
/// as "imports of `@earendil-works/pi-agent-core`".
fn is_corpus_source(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if name.ends_with(".d.ts") {
        return false;
    }
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("ts" | "mts" | "cts" | "js" | "mjs" | "cjs")
    )
}

/// `(specifier, name) -> the first few files that import it`.
///
/// Only value-position named imports count. A `type`-only clause is
/// erased before the engine sees the module, and a namespace import
/// binds whatever the module declares, so neither can fail to link on a
/// missing name.
fn corpus_imports(root: &Path) -> BTreeMap<(String, String), Vec<String>> {
    let mut out: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for path in corpus_files(root) {
        let Ok(source) = std::fs::read_to_string(&path) else {
            continue;
        };
        if !source.contains(SDK_SCOPE) {
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .display()
            .to_string();
        for imported in typed_import_names_for(&source) {
            if imported.namespace
                || imported.exported == "default"
                || !imported.specifier.starts_with(SDK_SCOPE)
            {
                continue;
            }
            let files = out
                .entry((imported.specifier, imported.exported))
                .or_default();
            if files.len() < 3 {
                files.push(relative.clone());
            }
        }
    }
    out
}

fn entry_at(id: &str, path: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: PathBuf::from(path),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

/// The shim's own inventory, read through the real host so the answer is
/// the one the linker sees.
async fn load_manifest() -> serde_json::Value {
    let source = r##"
        export default function (pi) {
            pi.registerTool({
                name: "corpus_manifest",
                label: "corpus manifest",
                description: "returns the shim's SDK module inventory",
                parameters: { type: "object", properties: {} },
                execute: (_toolCallId, params, _signal, _onUpdate, _ctx) => ({
                    content: [{ type: "text", text: "ok" }],
                    details: { manifest: globalThis.__pi_sdk_manifest() },
                }),
            });
        }
    "##;
    let host = JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: std::env::temp_dir().display().to_string(),
            project_trusted: true,
        },
        ..HostOptions::default()
    })
    .await
    .expect("host");
    host.load(
        entry_at("corpus_manifest", "/tmp/pi_sdk_corpus/manifest.mjs"),
        source,
    )
    .await
    .expect("load manifest probe");
    let outcome = host
        .execute_tool("corpus_manifest", &json!({}).to_string())
        .await
        .expect("execute manifest probe");
    assert!(!outcome.is_error, "{outcome:?}");
    // `__pi_sdk_manifest()` hands back a JSON **string**, not an object —
    // the boundary is a tool-call payload, so the manifest is serialised
    // rather than structured-cloned.
    let details = outcome.details.expect("details");
    let raw = details["manifest"].as_str().expect("manifest string");
    serde_json::from_str(raw).expect("manifest JSON")
}

/// The set of names a specifier answers, taken from the shim manifest.
fn declared(manifest: &serde_json::Value, specifier: &str) -> BTreeSet<String> {
    manifest
        .get(specifier)
        .and_then(|entry| entry.get("implemented"))
        .and_then(|list| list.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|name| name.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn every_sdk_name_the_installed_corpus_imports_is_answered_or_named() {
    let Some(root) = corpus_root() else {
        eprintln!(
            "skipping: no installed extension corpus (set PI_EXTENSION_CORPUS, or install \
             into ~/.pi/agent/npm/node_modules)"
        );
        return;
    };
    let files = corpus_files(&root);
    assert!(
        !files.is_empty(),
        "the corpus root {} has no source files, which would make this gate vacuous",
        root.display()
    );

    let imports = corpus_imports(&root);
    assert!(
        !imports.is_empty(),
        "no `@earendil-works/*` import was found under {}; the scan is broken, not the host",
        root.display()
    );

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let manifest = runtime.block_on(load_manifest());

    let by_specifier: BTreeMap<&str, BTreeSet<&str>> =
        imports
            .keys()
            .fold(BTreeMap::new(), |mut acc, (specifier, name)| {
                acc.entry(specifier.as_str())
                    .or_default()
                    .insert(name.as_str());
                acc
            });

    let mut unknown: Vec<String> = Vec::new();
    for (specifier, names) in &by_specifier {
        let answers = declared(&manifest, specifier);
        for name in names {
            let pending = PENDING.iter().any(|(s, n, _)| s == specifier && n == name);
            if answers.contains(*name) || pending {
                continue;
            }
            let files = &imports[&(specifier.to_string(), name.to_string())];
            unknown.push(format!(
                "{specifier} does not export `{name}`\n    imported by: {}",
                files.join(", ")
            ));
        }
    }

    assert!(
        unknown.is_empty(),
        "{} SDK name(s) the installed corpus imports cannot link:\n  {}",
        unknown.len(),
        unknown.join("\n  ")
    );
}

/// The other half. A [`PENDING`] row that has landed is a list that no
/// longer describes reality, and a stale row hides the next real gap
/// behind a reason that has stopped being true.
#[test]
fn every_pending_sdk_row_is_still_a_real_gap() {
    if PENDING.is_empty() {
        return;
    }
    let Some(root) = corpus_root() else {
        eprintln!("skipping: no installed extension corpus");
        return;
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let manifest = runtime.block_on(load_manifest());
    let imports = corpus_imports(&root);

    let mut landed: Vec<String> = Vec::new();
    for (specifier, name, why) in PENDING {
        if declared(&manifest, specifier).contains(*name) {
            landed.push(format!("{specifier}::{name} — {why}"));
        }
        assert!(
            imports.contains_key(&(specifier.to_string(), name.to_string())),
            "{specifier}::{name} is listed as pending but the installed corpus never imports it; \
             the row is not measuring anything"
        );
    }
    assert!(
        landed.is_empty(),
        "{} pending SDK row(s) have landed and must be closed in PENDING:\n  {}",
        landed.len(),
        landed.join("\n  ")
    );
}
