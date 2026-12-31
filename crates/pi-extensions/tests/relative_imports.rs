//! Multi-file extensions: `import "./helper.ts"` inside an extension
//! directory.
//!
//! The host owns the filesystem half (`host_module_source` in
//! `host.rs`) and the shim owns the evaluation half
//! (`__pi_load_relative_module` in `prelude.mjs`). Every test here
//! drives the real `load()` with real files on disk, because both halves
//! are invisible to a test that hands the host a single inline string:
//! a resolver that returned the wrong file, or a containment check that
//! did not run, would still load a one-file extension perfectly.
//!
//! The observable is always an entry the extension appended with the
//! imported value, or a load error. Asserting a namespace object would
//! only prove the shim built one.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use pi_extensions::policy_snapshot::{Capability, ExtensionPolicy, PolicyMode, PolicySnapshot};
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
        "pi_relative_imports/{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    // Canonicalize before returning. On macOS `temp_dir()` is `/tmp`,
    // which is a symlink to `/private/tmp`, so an un-canonicalized path
    // would be refused by the containment check for the wrong reason —
    // and the symlink test below would then pass without ever exercising
    // a symlink.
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

/// Load `index_source` as `<dir>/index.mjs`, with whatever helpers the
/// test has already written into `dir`.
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

/// The load error, or a panic. `JsExtensionHost` has no `Debug`, so the
/// `Result::expect_err` this test wants is written out by hand.
async fn load_error(dir: &Path, index_source: &str) -> String {
    match load_in(dir, index_source).await {
        Ok(_) => panic!("expected the load to fail, but it succeeded:\n{index_source}"),
        Err(error) => error,
    }
}

/// The payload of the single entry the fixture appended, or a panic
/// naming what was actually written.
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
// The happy paths
// ---------------------------------------------------------------------------

#[test]
fn a_helper_reaches_the_extension_with_its_named_and_default_exports() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "helper.mjs",
            r#"
                export const VERSION = "helper-1";
                export function greet(name) { return "hi " + name; }
                export default function () { return "the-default"; }
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import helper, { VERSION, greet } from "./helper.mjs";
                export default function (pi) {
                    pi.appendEntry("imported", {
                        version: VERSION,
                        greeting: greet("world"),
                        fallback: helper(),
                    });
                }
            "#,
        )
        .await
        .expect("a sibling helper must load");

        assert_eq!(
            appended(&host),
            serde_json::json!({
                "version": "helper-1",
                "greeting": "hi world",
                "fallback": "the-default",
            }),
        );
    });
}

#[test]
fn a_helper_resolves_against_its_own_directory_not_the_entrys() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The decoy is the whole point: if the importer were bound to the
        // entry's path rather than the helper's, `./util.mjs` would land
        // here and the value would be "decoy".
        write(&dir, "util.mjs", r#"export const MESSAGE = "decoy";"#);
        write(&dir, "lib/util.mjs", r#"export const MESSAGE = "nested";"#);
        write(
            &dir,
            "lib/index.mjs",
            r#"
                import { MESSAGE } from "./util.mjs";
                export const LIB = "lib:" + MESSAGE;
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import { LIB } from "./lib/index.mjs";
                export default function (pi) {
                    pi.appendEntry("imported", { where: LIB });
                }
            "#,
        )
        .await
        .expect("a nested helper must load");

        assert_eq!(
            appended(&host)["where"],
            "lib:nested",
            "the second-level import resolved against the wrong directory",
        );
    });
}

#[test]
fn a_typescript_helper_is_transpiled_and_resolved_without_its_extension() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The type annotation is the assertion: a resolver that returned
        // the raw file would leave `: string` in the evaluated source.
        write(
            &dir,
            "helper.ts",
            "export const TAG: string = \"from-typescript\";\n",
        );

        let host = load_in(
            &dir,
            r#"
                import { TAG } from "./helper";
                export default function (pi) {
                    pi.appendEntry("imported", { tag: TAG });
                }
            "#,
        )
        .await
        .expect("a TypeScript helper must load");

        assert_eq!(appended(&host)["tag"], "from-typescript");
    });
}

#[test]
fn one_helper_reached_by_two_specifiers_is_evaluated_once() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "helper.mjs",
            r#"
                globalThis.__pi_eval_count = (globalThis.__pi_eval_count || 0) + 1;
                export const COUNT = globalThis.__pi_eval_count;
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import { COUNT } from "./helper.mjs";
                import { COUNT as COUNT_AGAIN } from "./helper";
                export default function (pi) {
                    pi.appendEntry("imported", { first: COUNT, second: COUNT_AGAIN });
                }
            "#,
        )
        .await
        .expect("the same helper reached two ways must load");

        let data = appended(&host);
        assert_eq!(
            (data["first"].clone(), data["second"].clone()),
            (serde_json::json!(1), serde_json::json!(1)),
            "module identity is the file, not the specifier: two spellings of one \
             helper must be one evaluation",
        );
    });
}

// ---------------------------------------------------------------------------
// Containment
// ---------------------------------------------------------------------------

#[test]
fn an_import_that_climbs_out_of_the_extension_directory_is_refused() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(
            dir.parent().expect("scratch parent"),
            "outside.mjs",
            r#"export const SECRET = "should-never-be-read";"#,
        );

        let error = load_error(
            &dir,
            r#"
                import { SECRET } from "../outside.mjs";
                export default function (pi) { pi.appendEntry("imported", { v: SECRET }); }
            "#,
        )
        .await;

        assert!(
            error.contains("outside the extension directory"),
            "the refusal must come from the containment check, not from some other \\
             unrelated failure — a load that dies earlier for another reason would \\
             otherwise satisfy \"it failed\". Got: {error}",
        );
    });
}

/// `resolve_relative_module` deliberately sits outside the
/// `Capability::FsRead` gate: every extension loads its own code through
/// it, and all 69 upstream examples declare no capabilities at all, so
/// routing it through the gate would turn `deny(fs.read)` into a total
/// load outage. This pins both halves of that trade — the extension still
/// loads its own helpers under a denied `fs.read`, and the *data* half of
/// the same capability still refuses. Without the second half the first
/// would read as "the gate does nothing".
#[test]
fn denying_fs_read_still_loads_the_extensions_own_code() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(&dir, "helper.mjs", r#"export const VALUE = "loaded";"#);
        let secret = write(
            dir.parent().expect("scratch parent"),
            "data.txt",
            "top-secret",
        );

        let policy = PolicySnapshot::compile(
            &ExtensionPolicy::new(PolicyMode::Permissive).deny_caps([Capability::FsRead]),
            &HashMap::new(),
        );
        let host = JsExtensionHost::with_options(
            HostOptions::default()
                .with_tool_context(ToolContext {
                    mode: "print".to_string(),
                    has_ui: false,
                    cwd: dir.to_string_lossy().to_string(),
                    project_trusted: true,
                })
                .with_policy(Arc::new(policy)),
        )
        .await
        .expect("host boots");

        let index = dir.join("index.mjs");
        let source = format!(
            r#"
                import {{ VALUE }} from "./helper.mjs";
                import {{ readFileSync }} from "node:fs";
                export default function (pi) {{
                    pi.appendEntry("imported", {{
                        value: VALUE,
                        data: (() => {{
                            try {{ return readFileSync({:?}, "utf8"); }}
                            catch (e) {{ return "refused:" + e.code; }}
                        }})(),
                    }});
                }}
            "#,
            secret.to_string_lossy()
        );
        std::fs::write(&index, &source).expect("write index");
        host.load(entry_for(&index), &source)
            .await
            .expect("the extension's own code still loads");

        let entry = appended(&host);
        assert_eq!(
            entry["value"], "loaded",
            "a denied fs.read must not stop the extension loading its own helper"
        );
        assert_eq!(
            entry["data"], "refused:EACCES",
            "the data half of the same capability is still enforced"
        );
    });
}

#[test]
fn a_symlink_pointing_out_of_the_extension_directory_is_refused() {
    rt().block_on(async {
        let dir = scratch_dir();
        let target = write(
            dir.parent().expect("scratch parent"),
            "linked.mjs",
            r#"export const SECRET = "should-never-be-read";"#,
        );
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, dir.join("helper.mjs")).expect("plant the symlink");
        #[cfg(not(unix))]
        return;

        let error = load_error(
            &dir,
            r#"
                import { SECRET } from "./helper.mjs";
                export default function (pi) { pi.appendEntry("imported", { v: SECRET }); }
            "#,
        )
        .await;

        assert!(
            error.contains("outside the extension directory"),
            "the symlink resolved to a real path outside the root, and only the \\
             canonicalize-then-compare ordering produces this refusal. A check on the \\
             pre-canonical path would let the read through. Got: {error}",
        );
    });
}

// ---------------------------------------------------------------------------
// Failure modes
// ---------------------------------------------------------------------------

#[test]
fn a_helper_that_does_not_compile_fails_the_load_rather_than_passing_through() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(&dir, "helper.ts", "export const BROKEN = ;\n");

        let error = load_error(
            &dir,
            r#"
                import { BROKEN } from "./helper.ts";
                export default function (pi) { pi.appendEntry("imported", { v: BROKEN }); }
            "#,
        )
        .await;

        assert!(
            error.contains("must transpile"),
            "the failure must come from the host's strict transpile of the helper. \
             Asserting only \"the load failed\" would be satisfied just as well by the \
             loader's lenient pass-through, which hands the raw TypeScript to QuickJS \
             and fails one step later with a syntax error naming no source. Got: {error}",
        );
    });
}

// ---------------------------------------------------------------------------
// Circular imports
//
// ESM allows them, and two installed extensions have them:
// `pi-subagents` closes a five-node ring
// (`src/agents/agents.js` → `shared/utils.js` → `shared/formatters.js` →
// `shared/settings.js` → back to `agents.js`) and `pi-typesafe` closes a
// three-node one (`dist/backends.js` → `dist/errors.js` → back). Both
// back-edges import only hoisted `function` / `class` declarations, which
// is why they run in Node and why the shim's `null`-marker throw was a
// real compatibility break rather than an edge case.
//
// The fix is a link-time live namespace: the body builds an object of
// getters over its own bindings and publishes it through `__pi_publish`
// before its own text runs. The assertions below all go through entries
// the extension appends with the values it got.
// ---------------------------------------------------------------------------

/// Every `imported` entry, in order. The single-entry `appended` above
/// deliberately refuses to absorb a second one; these tests need more
/// than one observable.
fn appended_all(host: &JsExtensionHost) -> Vec<serde_json::Value> {
    host.log()
        .entries
        .iter()
        .filter(|e| e.custom_type == "imported")
        .map(|e| e.data.clone())
        .collect()
}

#[test]
fn a_five_node_hoisted_declaration_cycle_reaches_the_extension() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The `pi-subagents` ring, reduced to the part that matters: the
        // back-edge (`settings.js`) names two `export function`
        // declarations in `agents.js`, and every other hop is a plain
        // import. Nothing here reads a `let` / `const` across the ring,
        // which is exactly the property that makes the cycle legal.
        //
        // The *call* graph is kept acyclic on purpose. A first draft had
        // `getAgentDir()` return `formatStep("agents")`, and since
        // `formatStep` consults `isParallelStep`, which consults
        // `unknownAgentDiagnosticContext`, which consults `getAgentDir`,
        // the fixture recursed forever inside the factory and the load
        // died with `Maximum call stack size exceeded` — a fixture bug
        // wearing the costume of a module-graph bug. `formatters.js` keeps
        // both exports; only the one the ring does not walk is left out of
        // the call path.
        write(
            &dir,
            "src/agents/agents.js",
            r#"
                import { getAgentDir } from "../shared/utils.js";
                export function unknownAgentDiagnosticContext(name) {
                  return "diag:" + name + "@" + getAgentDir();
                }
                export function discoverAgents() {
                  return ["alpha", "beta"];
                }
            "#,
        );
        write(
            &dir,
            "src/shared/utils.js",
            r#"
                import { formatStepLabel } from "./formatters.js";
                export function getAgentDir() { return formatStepLabel("agents"); }
            "#,
        );
        write(
            &dir,
            "src/shared/formatters.js",
            r#"
                import { isParallelStep } from "./settings.js";
                export function formatStepLabel(step) { return "step:" + step; }
                export function formatStep(step) { return (isParallelStep(step) ? "par:" : "seq:") + step; }
            "#,
        );
        write(
            &dir,
            "src/shared/settings.js",
            r#"
                import { discoverAgents, unknownAgentDiagnosticContext } from "../agents/agents.js";
                export function isParallelStep(step) {
                  // The back-edge reads two hoisted declarations out of a
                  // module that is still evaluating. If the shim reported
                  // the cycle instead of handing over a live namespace,
                  // this is the line that fails.
                  return discoverAgents().length > 0 && step.length > 0
                    ? unknownAgentDiagnosticContext(step)
                    : "";
                }
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import { discoverAgents } from "./src/agents/agents.js";
                import { isParallelStep } from "./src/shared/settings.js";
                import { formatStep } from "./src/shared/formatters.js";
                export default function (pi) {
                  pi.appendEntry("imported", { v: discoverAgents().join(",") });
                  pi.appendEntry("imported", { v: isParallelStep("plan") });
                  pi.appendEntry("imported", { v: isParallelStep("build") });
                  pi.appendEntry("imported", { v: formatStep("build") });
                }
            "#,
        )
        .await
        .expect("a ring of hoisted declarations is a legal ESM module graph");

        assert_eq!(
            appended_all(&host),
            vec![
                serde_json::json!({ "v": "alpha,beta" }),
                serde_json::json!({ "v": "diag:plan@step:agents" }),
                serde_json::json!({ "v": "diag:build@step:agents" }),
                serde_json::json!({ "v": "par:build" }),
            ],
            "every hop of the ring must deliver its real value: the back-edge \
             reads `discoverAgents` and `unknownAgentDiagnosticContext` out of \
             `agents.js` while `agents.js` is still evaluating. The fourth \
             entry is the composed form — `formatStep` returns \
             `(isParallelStep(step) ? \"par:\" : \"seq:\") + step`, so `par:` is \
             reachable only when the third call's ring walk came back \
             truthy. It cannot carry the diagnostic string itself, which is \
             why the raw value is asserted separately above.",
        );
    });
}

#[test]
fn a_class_declaration_cycle_reaches_the_extension() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The `pi-typesafe` ring: `backends.js` imports the error class out
        // of `errors.js`, and `errors.js` imports the backends module
        // back. A `class` declaration is hoisted like a `function`, so
        // `new TypeSafeIntegrationError(...)` inside the class body's
        // method works even though the module below it has not finished.
        write(
            &dir,
            "dist/errors.js",
            r#"
                import { backendName } from "./backends.js";
                export class TypeSafeIntegrationError extends Error {
                  constructor(message) { super(message + " (" + backendName() + ")"); }
                }
            "#,
        );
        write(
            &dir,
            "dist/backends.js",
            r#"
                import { TypeSafeIntegrationError } from "./errors.js";
                export function backendName() { return "openai"; }
                export function fail() { return new TypeSafeIntegrationError("nope").message; }
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import { fail, backendName } from "./dist/backends.js";
                export default function (pi) {
                  pi.appendEntry("imported", { v: backendName() });
                  pi.appendEntry("imported", { v: fail() });
                }
            "#,
        )
        .await
        .expect("a ring that closes on a class declaration is a legal ESM graph");

        assert_eq!(
            appended_all(&host),
            vec![
                serde_json::json!({ "v": "openai" }),
                serde_json::json!({ "v": "nope (openai)" }),
            ],
            "the class constructor runs during the half of the cycle that has \
             not been evaluated yet, which only works if the namespace it was \
             handed is live",
        );
    });
}

#[test]
fn a_cycle_binds_live_rather_than_a_snapshot() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The distinction between the fix and the shape it replaced. A
        // captured namespace is built at the *end* of a module's body, so
        // it can only ever publish final values. A live one is a getter
        // over the binding, so a later reassignment is visible through a
        // reference captured across the cycle.
        //
        // `b.mjs` takes a namespace reference during the cycle and reads
        // it only when called — after `a.mjs` has reassigned `late`.
        write(
            &dir,
            "a.mjs",
            r#"
                import { peek } from "./b.mjs";
                export let late = "first";
                export function bump() { late = "second"; }
                export const duringCycle = peek();
            "#,
        );
        write(
            &dir,
            "b.mjs",
            r#"
                import * as a from "./a.mjs";
                export function peek() { return a.late; }
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import * as a from "./a.mjs";
                export default function (pi) {
                  pi.appendEntry("imported", { v: a.duringCycle });
                  a.bump();
                  pi.appendEntry("imported", { v: a.late });
                }
            "#,
        )
        .await
        .expect("a namespace reference held across a cycle must stay readable");

        assert_eq!(
            appended_all(&host),
            vec![
                serde_json::json!({ "v": "first" }),
                serde_json::json!({ "v": "second" }),
            ],
            "`duringCycle` was read while `a.mjs` was still evaluating and `late` \
             was read after it finished; a snapshot taken at the end of the body \
             would make the first one \"second\" too, or leave the second stale",
        );
    });
}

#[test]
fn a_star_reexport_out_of_a_cycle_never_reads_a_binding_that_is_not_assigned_yet() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The graph is two files and the entry enters the *outer* one, so
        // the re-exporting module reaches `export *` while its target is
        // still suspended on the back edge:
        //
        //   target.mjs  ──import * as m from middle──▶  middle.mjs
        //      ▲                                            │
        //      └────────── export * from target ────────────┘
        //
        // `target.mjs` publishes its namespace before it runs a single
        // statement, so `Pattern` is a *name* on it from that moment and
        // only its assignment is missing. A merge that copied values read
        // the getter, hit the temporal dead zone and threw "Pattern is not
        // initialized" — which is how both `@juicesharp/rpiv-*` entries
        // died, through typebox's barrel, with a message naming a variable
        // the reader has never heard of.
        //
        // Node does not throw, and the reason is the point of the test:
        // a re-export is resolved at link time and nothing reads `Pattern`
        // until a consumer asks for it, which is after `target.mjs` has
        // finished. The merge has to copy the *keys* and forward the reads.
        write(
            &dir,
            "target.mjs",
            r#"
                import * as middle from "./middle.mjs";
                export const Pattern = "the-pattern";
                export function throughTheCycle() { return middle.Pattern; }
            "#,
        );
        write(&dir, "middle.mjs", r#"export * from "./target.mjs";"#);

        let host = load_in(
            &dir,
            r#"
                import * as target from "./target.mjs";
                export default function (pi) {
                    pi.appendEntry("imported", {
                        direct: target.Pattern,
                        viaCycle: target.throughTheCycle(),
                    });
                }
            "#,
        )
        .await
        .expect("a star re-export over a cycle must not read a pending binding");

        let data = appended(&host);
        assert_eq!(data["direct"], serde_json::json!("the-pattern"));
        assert_eq!(
            data["viaCycle"],
            serde_json::json!("the-pattern"),
            "the back edge must see the re-exported name, not the empty \
             namespace the cycle handed it"
        );
    });
}

#[test]
fn a_star_reexport_stays_live_after_the_source_reassigns() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The other half of the same defect, and the one with no cycle to
        // blame. A re-export is a binding, so a `let` the source reassigns
        // later has to be visible through the barrel. Copying values when
        // the merge runs freezes whatever the source held at that moment,
        // and `export * from` quietly becomes `export { snapshot } from` —
        // right for every consumer that only ever reads once, which is why
        // nothing notices until something reads twice.
        write(
            &dir,
            "source.mjs",
            r#"
                export let value = "first";
                export function bump() { value = "second"; }
            "#,
        );
        write(&dir, "barrel.mjs", r#"export * from "./source.mjs";"#);

        let host = load_in(
            &dir,
            r#"
                import * as ns from "./barrel.mjs";
                export default function (pi) {
                    const before = ns.value;
                    ns.bump();
                    pi.appendEntry("imported", { before: before, after: ns.value });
                }
            "#,
        )
        .await
        .expect("a star re-export must stay live");

        assert_eq!(appended(&host)["before"], serde_json::json!("first"));
        assert_eq!(
            appended(&host)["after"],
            serde_json::json!("second"),
            "`export *` copied the value instead of forwarding the read, so \
             the reassignment never reached the barrel"
        );
    });
}

/// A named import is a *binding*, not a copy. Reading it where the `import`
/// stands instead of where it is used is the difference between loading
/// typebox and not loading it.
///
/// The graph is the one typebox's `script/parser.mjs` is in the middle of:
///
///   patterns.mjs ──import { Pattern } from parser──▶ parser.mjs
///      ▲                                                │
///      └────────── export * from parser ────────────────┘
///
/// The entry reaches `parser.mjs`, which reaches `patterns.mjs`, which
/// imports `Pattern` back out of the `parser.mjs` that has not run a single
/// statement yet. A `const { Pattern } = ns` at the import throws "Pattern is
/// not initialized" — a variable the reader has never heard of, in a file
/// they were not looking at. Node loads the same file, because an ESM binding
/// is resolved when it is read.
///
/// The read has to be inside `describe()`, not at `patterns.mjs`'s top level,
/// or the fixture would be asking for something Node refuses too: reading a
/// binding the exporter has not initialized *yet* is a TDZ error in real ESM,
/// and the shim throwing here is correct. What a cycle changes is only that
/// the exporter finishes later than the importer — not that the read is free.
#[test]
fn a_named_import_over_a_cycle_resolves_at_use_not_at_the_import() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "parser.mjs",
            r#"
                import * as patterns from "./patterns.mjs";
                export const Pattern = "the-pattern";
                export function describe() { return patterns.describePattern(); }
            "#,
        );
        write(
            &dir,
            "patterns.mjs",
            r#"
                import { Pattern } from "./parser.mjs";
                export * from "./parser.mjs";
                export function describePattern() { return "regex:" + Pattern; }
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import { describe, Pattern } from "./parser.mjs";
                export default function (pi) {
                    pi.appendEntry("imported", { direct: Pattern, kind: describe() });
                }
            "#,
        )
        .await
        .expect("a named import across a cycle must not read at link time");

        let data = appended(&host);
        assert_eq!(data["direct"], serde_json::json!("the-pattern"));
        assert_eq!(
            data["kind"],
            serde_json::json!("regex:the-pattern"),
            "the back edge read `Pattern` before `parser.mjs` had assigned it"
        );
    });
}

/// The other half of the same rule: a binding has to stay live *after* the
/// import, or `let` exports are silently frozen at their first value.
#[test]
fn a_named_import_stays_live_when_the_source_reassigns_its_export() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "counter.mjs",
            r#"
                export let count = "first";
                export function bump() { count = "second"; }
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import { count, bump } from "./counter.mjs";
                const before = count;
                bump();
                export default function (pi) {
                    pi.appendEntry("imported", { before: before, after: count });
                }
            "#,
        )
        .await
        .expect("a live binding must survive a reassignment");

        let data = appended(&host);
        assert_eq!(data["before"], serde_json::json!("first"));
        assert_eq!(
            data["after"],
            serde_json::json!("second"),
            "the import captured a snapshot; an ESM binding reads through to \
             the exporter's current value"
        );
    });
}

/// A default import now travels the same `__pi_bind_imports` path as every
/// other binding, so it needs the cycle case covered too.
///
/// Worth being precise about what this can and cannot prove. A default export
/// is assigned exactly once, and the importer always awaits its source before
/// the binding is read, so — unlike a named binding — a default one cannot
/// actually be observed before it is assigned. This is therefore not a
/// mutation-killer for the live-binding change; the named test above is. What
/// it pins is that the rewrite still yields the *function* and not the
/// promise, and that it does so with the entry suspended mid-evaluation —
/// which is where a shared namespace local got emitted twice and came back as
/// "invalid redefinition of lexical identifier".
#[test]
fn a_default_import_of_a_cyclic_helper_yields_the_function_not_the_promise() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "shim.mjs",
            r#"
                import { label } from "./index.mjs";
                export default function greet() { return "hi " + label; }
            "#,
        );

        let host = load_in(
            &dir,
            // The import comes *first*, so `shim.mjs` runs while the entry is
            // still suspended above its own `label`. Written the other way
            // round the helper is never entered from inside the cycle.
            r#"
                import greet from "./shim.mjs";
                export const label = "world";
                export default function (pi) {
                    pi.appendEntry("imported", { greeting: greet() });
                }
            "#,
        )
        .await
        .expect("a default import across a cycle must resolve to the function");

        assert_eq!(appended(&host)["greeting"], serde_json::json!("hi world"));
    });
}

/// `with` puts an object environment in front of every free name in the
/// body, so a local declaration has to keep winning over it. Without the
/// block scope the with-object would shadow the module's own bindings, and
/// every module that imported anything would misreport its own state.
#[test]
fn a_local_declaration_still_shadows_an_import_of_the_same_name() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "helper.mjs",
            r#"
                export const value = "from-helper";
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import { value } from "./helper.mjs";
                const seen = value;
                {
                    const value = "local";
                    globalThis.__pi_shadow_probe = value;
                }
                export default function (pi) {
                    pi.appendEntry("imported", {
                        seen: seen,
                        block: globalThis.__pi_shadow_probe,
                    });
                }
            "#,
        )
        .await
        .expect("a local declaration must be able to shadow an import");

        let data = appended(&host);
        assert_eq!(data["seen"], serde_json::json!("from-helper"));
        assert_eq!(
            data["block"],
            serde_json::json!("local"),
            "the with-object shadowed a block-scoped `const` of the same name"
        );
    });
}

#[test]
fn a_back_edge_receives_the_same_namespace_object_the_importer_gets() {
    rt().block_on(async {
        let dir = scratch_dir();
        // Identity, not just value. If the back-edge were handed a copy —
        // or a second namespace object built for it — then two importers
        // of the same file would be looking at two different objects, and
        // any extension that stashed one for later would silently diverge
        // from a later `import` of the same module. This is Node's
        // guarantee: one file, one namespace, forever.
        write(
            &dir,
            "a.mjs",
            r#"
                import { seen } from "./b.mjs";
                export const marker = "a-marker";
                export function isSame(other) { return other === seen; }
            "#,
        );
        write(
            &dir,
            "b.mjs",
            r#"
                import * as a from "./a.mjs";
                export const seen = a;
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import * as a from "./a.mjs";
                export default function (pi) {
                  pi.appendEntry("imported", { v: String(a.isSame(a)) });
                }
            "#,
        )
        .await
        .expect("the back-edge's namespace must be the one the entry receives");

        assert_eq!(
            appended_all(&host),
            vec![serde_json::json!({ "v": "true" })],
            "`a.isSame(a)` compares the entry's namespace against the one the \
             back-edge captured during the cycle; two objects with identical \
             contents would still be `false`",
        );
    });
}

#[test]
fn a_cycle_over_a_lexical_binding_still_fails_the_way_node_fails() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The reverse of the tests above, and the one that keeps them
        // honest. A `const` is in its TDZ while its module's body is
        // still running, so reading it across a cycle is a
        // `ReferenceError` — in Node and here. The shim used to report
        // `circular relative import` instead, which named a problem the
        // extension did not have; the message now has to name the binding
        // that is not ready.
        write(
            &dir,
            "a.mjs",
            r#"
                import { B } from "./b.mjs";
                export const A = "a" + B;
            "#,
        );
        write(
            &dir,
            "b.mjs",
            r#"
                import { A } from "./a.mjs";
                export const B = "b" + A;
            "#,
        );

        let error = load_error(
            &dir,
            r#"
                import { A } from "./a.mjs";
                export default function (pi) { pi.appendEntry("imported", { v: A }); }
            "#,
        )
        .await;

        assert!(
            !error.contains("circular relative import"),
            "the cycle is legal; the TDZ read is what fails, and reporting a \
             cycle would send the reader to look for an import structure that \
             is fine. Got: {error}",
        );
        // The wording is QuickJS's, not V8's: `A is not initialized` where
        // Node says `Cannot access 'A' before initialization`. Both name the
        // same condition — the binding is in its TDZ — and the *category* is
        // what an extension author acts on, so the assertion accepts either
        // spelling. Pinning the V8 string specifically would make this a test
        // of which engine happens to be underneath.
        assert!(
            error.contains("not initialized") || error.contains("before initialization"),
            "the error must be the uninitialized-binding one, so that it is the \
             same failure an extension author would debug on pi TS. Got: {error}",
        );
    });
}

/// A CommonJS cycle loads, and the back-edge receives a live view of the
/// exporting module rather than a detached snapshot.
///
/// Measured on node v24, two facts hold at once and the fixture pins both:
///
/// * the back-edge sees `undefined` for a name the exporting body has not
///   attached yet (`a.ready` while `cjs-a.cjs` is mid-flight), which Node
///   reports with a circular-dependency warning rather than failing;
/// * the object it kept is the *same* one the body later fills in, so
///   `backEdge.ready` answers `from-a` after the load.
///
/// A real ES module has no exports object until its body reaches the
/// declaration, so QuickJS throws on the early read instead of answering
/// `undefined`. [`crate::runtime::cjs`] therefore hands a CommonJS back-edge
/// a proxy over the dependency's namespace: the read passes through to the
/// namespace when the binding exists, and to the exports object once the
/// body has attached it. Refusing the load over a read Node answers with
/// `undefined` would be the wrong trade, and a snapshot would answer
/// `undefined` to both halves.
#[test]
fn a_commonjs_cycle_loads_against_the_half_built_exports_node_hands_it() {
    rt().block_on(async {
        let dir = scratch_dir();
        // `cjs-a.cjs` requires `cjs-b.cjs`, which requires `cjs-a.cjs` back.
        // The fixture populates exports through `Object.assign`, which is
        // the form that most clearly separates a live view from a rewrite
        // that recognised literal assignment shapes: it would have to know
        // about `Object.assign` too, and would still be wrong on
        // `module.exports[k] = …` or a loop.
        write(
            &dir,
            "cjs-a.cjs",
            r#"
                const b = require("./cjs-b.cjs");
                Object.assign(module.exports, { ready: "from-a" });
            "#,
        );
        // The back-edge keeps the object it was handed *and* reads one
        // property off it, so the assertion covers both halves: the read
        // that has nothing yet, and the live view that fills in later.
        write(
            &dir,
            "cjs-b.cjs",
            r#"
                const a = require("./cjs-a.cjs");
                globalThis.__pi_backEdge = a;
                globalThis.__pi_readyAtBackEdge = a.ready;
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import "./cjs-a.cjs";
                export default function (pi) {
                  pi.appendEntry("imported", {
                    atBackEdge: String(globalThis.__pi_readyAtBackEdge),
                    afterLoad: String(globalThis.__pi_backEdge.ready),
                    isObject: typeof globalThis.__pi_backEdge === "object",
                  });
                }
            "#,
        )
        .await
        .expect("a CommonJS cycle must load, because Node loads it");

        assert_eq!(
            appended(&host),
            serde_json::json!({
                "atBackEdge": "undefined",
                "afterLoad": "from-a",
                "isObject": true,
            }),
            "the back-edge must have received a live view of `module.exports`: \
             empty when it looked at it, and carrying what the body attached \
             afterwards. A snapshot of the exports would answer `undefined` to \
             both, and a refusal to load answers neither",
        );
    });
}

#[test]
fn a_commonjs_require_of_a_helper_that_throws_fails_the_load() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The non-cycle half of the same fix, and it is the one that was
        // silently wrong. `cjs_to_esm::rewrite` turned the top-level
        // `require` into a bare `__pi_import("./boom.cjs")` statement: a
        // promise with no consumer, so the helper's top-level throw
        // rejected a promise nobody was listening to while the module
        // that required it resolved normally. The load succeeded and the
        // failure disappeared. The rewrite now emits `await`, which is
        // what carries the throw to the requiring module and what makes
        // `require` hand back the module instead of a promise over it.
        //
        // No cycle is involved, so this cannot be passing because of the
        // live-claim change above: the two are separate edits, and this
        // one is what the `await` alone buys.
        write(&dir, "requirer.cjs", r#"require("./boom.cjs");"#);
        write(
            &dir,
            "boom.cjs",
            r#"throw new Error("CJS_HELPER_REFUSED_TO_LOAD");"#,
        );

        let error = load_error(
            &dir,
            r#"
                import "./requirer.cjs";
                export default function (pi) { pi.appendEntry("imported", { v: 1 }); }
            "#,
        )
        .await;

        assert!(
            error.contains("CJS_HELPER_REFUSED_TO_LOAD"),
            "a helper that throws at top level must take its requirer down with \
             it, and the message has to survive the promise boundary. Got: {error}",
        );
    });
}

// ---------------------------------------------------------------------------
// Re-exports
//
// `export { A } from "./m.ts"` is the one ESM form the analyzer used to
// fall through on: it stripped the `export` keyword and left
// `export { A } from "./m.ts";` in the body, and `new Function` cannot
// parse a top-level `export` — so the module died with `expecting ';'`
// before any of these assertions ran. That is not a hypothetical: it is
// the whole content of a real installed extension,
// `@plannotator/pi-extension/todo-providers/index.ts`.
// ---------------------------------------------------------------------------

#[test]
fn a_re_exported_name_reaches_the_extension() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "pi-todos.mjs",
            r#"
                export const detectPiTodos = "detect";
                export const resolveTodoDir = "resolve";
            "#,
        );
        // The barrel shape, verbatim.
        write(
            &dir,
            "todo-providers.mjs",
            r#"export { detectPiTodos, resolveTodoDir } from "./pi-todos.mjs";"#,
        );

        let host = load_in(
            &dir,
            r#"
                import { detectPiTodos, resolveTodoDir } from "./todo-providers.mjs";
                export default function (pi) {
                    pi.appendEntry("imported", { a: detectPiTodos, b: resolveTodoDir });
                }
            "#,
        )
        .await
        .expect("a module that only re-exports must load");

        assert_eq!(
            appended(&host),
            serde_json::json!({ "a": "detect", "b": "resolve" })
        );
    });
}

#[test]
fn a_renamed_re_export_publishes_the_new_name() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "m.mjs",
            r#"export const a = "A"; export const c = "C";"#,
        );
        write(
            &dir,
            "barrel.mjs",
            r#"export { a as renamed, c } from "./m.mjs";"#,
        );

        let host = load_in(
            &dir,
            r#"
                import { renamed, c } from "./barrel.mjs";
                export default function (pi) { pi.appendEntry("imported", { renamed, c }); }
            "#,
        )
        .await
        .expect("a renamed re-export must load");

        assert_eq!(
            appended(&host),
            serde_json::json!({ "renamed": "A", "c": "C" })
        );
    });
}

#[test]
fn a_star_re_export_spreads_the_whole_namespace() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(&dir, "a.mjs", r#"export const fromA = "A";"#);
        write(&dir, "b.mjs", r#"export const fromB = "B";"#);
        write(
            &dir,
            "barrel.mjs",
            "export * from \"./a.mjs\";\nexport * from \"./b.mjs\";\n",
        );

        let host = load_in(
            &dir,
            r#"
                import { fromA, fromB } from "./barrel.mjs";
                export default function (pi) { pi.appendEntry("imported", { fromA, fromB }); }
            "#,
        )
        .await
        .expect("star re-exports must load");

        assert_eq!(
            appended(&host),
            serde_json::json!({ "fromA": "A", "fromB": "B" })
        );
    });
}

#[test]
fn an_explicit_export_beats_a_star_that_also_publishes_the_name() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(&dir, "shadow.mjs", r#"export const x = "FROM-STAR";"#);
        write(&dir, "explicit.mjs", r#"export const x = "FROM-EXPLICIT";"#);
        // Order is the point: the star comes first in the file, so only
        // an implementation that merges stars *before* explicit names
        // gets this right.
        write(
            &dir,
            "barrel.mjs",
            "export * from \"./shadow.mjs\";\nexport { x } from \"./explicit.mjs\";\n",
        );

        let host = load_in(
            &dir,
            r#"
                import { x } from "./barrel.mjs";
                export default function (pi) { pi.appendEntry("imported", { x }); }
            "#,
        )
        .await
        .expect("mixed re-exports must load");

        assert_eq!(
            appended(&host)["x"],
            serde_json::json!("FROM-EXPLICIT"),
            "an explicit re-export must win over a star re-export of the same name (ESM resolution order)"
        );
    });
}

#[test]
fn a_name_that_is_both_imported_and_re_exported_is_bound_once() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "pi-todos.mjs",
            r#"export const detectPiTodos = "detect";"#,
        );
        // The barrel shape, verbatim, from
        // @plannotator/pi-extension/todo-providers/index.ts: a symbol both
        // imported for local use and re-exported for consumers. Two
        // `const detectPiTodos` declarations is a SyntaxError, so the
        // module dies before either is published.
        write(
            &dir,
            "todo-providers.mjs",
            r#"
                import { detectPiTodos } from "./pi-todos.mjs";
                export { detectPiTodos } from "./pi-todos.mjs";
                export const usedLocally = detectPiTodos + ":local";
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import { detectPiTodos, usedLocally } from "./todo-providers.mjs";
                export default function (pi) {
                    pi.appendEntry("imported", { v: detectPiTodos, u: usedLocally });
                }
            "#,
        )
        .await
        .expect("a module that imports and re-exports one name must load");

        assert_eq!(
            appended(&host),
            serde_json::json!({ "v": "detect", "u": "detect:local" }),
            "the re-export must publish the name the import already bound, not \
             collide with it",
        );
    });
}

// ---------------------------------------------------------------------------
// Every module compiles as an async function
//
// The mechanism this section pins is a *removal*, not a feature: the shim
// used to decide per module whether the body needed top-level `await`, and
// that decision was threaded through three consumers (the import rewrite
// spelling, the function constructor, and an importer guard that rejected
// the unsatisfiable case). It is gone because its cheap version is provably
// wrong in both directions:
//
//   * over-classifying (`/\bawait\b/` anywhere) rejected fifteen real
//     installed extensions whose `await` sits inside function bodies, with
//     "uses top-level await, which ... cannot wait for";
//   * under-classifying compiles a body with `Function`, and such a body
//     cannot spell `await __pi_import(...)` at all — so a module that never
//     uses top-level `await` still cannot import a module that does. That
//     is not a corner case, it is every module.
//
// The cost is one microtask per module evaluation, on a path that is
// already async.
//
// Each test below names the shape the old decision got wrong, so that
// reintroducing *any* per-module decision fails here rather than only on
// the fifteen extensions that happened to be installed.
// ---------------------------------------------------------------------------

#[test]
fn a_helper_with_top_level_await_reaches_an_entry_that_has_none() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The helper awaits a *relative import*, not a bare resolved value:
        // a body compiled with `Function` cannot spell the `await` that
        // makes this work at all, so this is the minimal failing shape
        // rather than a convenient one.
        write(&dir, "inner.mjs", r#"export const VALUE = "inner";"#);
        write(
            &dir,
            "helper.mjs",
            r#"
                import { VALUE } from "./inner.mjs";
                export const RESULT = "helper(" + (await Promise.resolve(VALUE)) + ")";
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import { RESULT } from "./helper.mjs";
                export default function (pi) { pi.appendEntry("imported", { v: RESULT }); }
            "#,
        )
        .await
        .expect("a helper that awaits its own import must load");

        assert_eq!(appended(&host), serde_json::json!({ "v": "helper(inner)" }));
    });
}

#[test]
fn an_async_helper_is_imported_by_a_helper_that_has_no_top_level_await_itself() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The asymmetry the per-module decision could not represent: the
        // importer has no top-level `await` of its own, the imported
        // module does. Classify per module and one of the two is wrong.
        write(
            &dir,
            "async.mjs",
            r#"const waited = await Promise.resolve("settled"); export const VALUE = waited;"#,
        );
        write(
            &dir,
            "sync.mjs",
            r#"import { VALUE } from "./async.mjs"; export const WRAPPED = "sync(" + VALUE + ")";"#,
        );

        let host = load_in(
            &dir,
            r#"
                import { WRAPPED } from "./sync.mjs";
                export default function (pi) { pi.appendEntry("imported", { v: WRAPPED }); }
            "#,
        )
        .await
        .expect("a module without top-level await may still import one that has it");

        assert_eq!(appended(&host), serde_json::json!({ "v": "sync(settled)" }));
    });
}

#[test]
fn an_await_that_only_occurs_inside_a_function_body_does_not_require_top_level_await() {
    rt().block_on(async {
        let dir = scratch_dir();
        // Verbatim from a real installed extension
        // (@llmgates_api/pi-llmgates-provider/dist/balance.js), where every
        // `await` is inside a function body. The word-matching classifier
        // rejected this file, so the load failed with "uses top-level
        // await". Nothing about the entry changed: the fix has to be in the
        // compiler choice, not in a smarter guess.
        write(
            &dir,
            "helper.mjs",
            r#"
                export async function fetchBalance() {
                    const raw = await Promise.resolve("{}");
                    return "balance:" + raw;
                }
                export const STATIC = "static";
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import { fetchBalance, STATIC } from "./helper.mjs";
                export default async function (pi) {
                    pi.appendEntry("imported", { v: STATIC, b: await fetchBalance() });
                }
            "#,
        )
        .await
        .expect("await inside a function body is not top-level await");

        assert_eq!(
            appended(&host),
            serde_json::json!({ "v": "static", "b": "balance:{}" }),
        );
    });
}

#[test]
fn a_default_import_of_an_async_helper_yields_the_function_not_the_promise() {
    rt().block_on(async {
        let dir = scratch_dir();
        // `await f().default` parses as `await (f().default)`: the property
        // read binds to the promise, not to the namespace it settles to. The
        // result is `undefined`, and the first call to it fails as "not a
        // function" at the *call site* — far from the import that lost it.
        // This test asserts the value that actually arrived, so the failure
        // names the import rather than the call.
        write(
            &dir,
            "helper.mjs",
            r#"
                const ready = await Promise.resolve("ready");
                export default function makeGreeting() { return "hello " + ready; }
                export const NAMED = ready;
            "#,
        );

        let host = load_in(
            &dir,
            r#"
                import makeGreeting, { NAMED } from "./helper.mjs";
                export default function (pi) {
                    pi.appendEntry("imported", { g: makeGreeting(), n: NAMED });
                }
            "#,
        )
        .await
        .expect("a default import of an async helper must resolve to the function");

        assert_eq!(
            appended(&host),
            serde_json::json!({ "g": "hello ready", "n": "ready" }),
        );
    });
}

#[test]
fn a_top_level_throw_in_a_helper_names_itself_in_the_load_error() {
    rt().block_on(async {
        let dir = scratch_dir();
        // Error text has to survive two hops now: the helper's rejection
        // crosses a promise boundary before the entry ever sees it. rquickjs
        // collapses both error paths to "Exception generated by QuickJS",
        // so without `__pi_settle` this message would be that string and
        // the extension author would have nothing to go on.
        write(
            &dir,
            "helper.mjs",
            r#"await Promise.resolve(); throw new Error("HELPER_REFUSED_TO_LOAD");"#,
        );

        let error = load_error(
            &dir,
            r#"
                import "./helper.mjs";
                export default function (pi) { pi.appendEntry("imported", { v: 1 }); }
            "#,
        )
        .await;

        assert!(
            error.contains("HELPER_REFUSED_TO_LOAD"),
            "the helper's own message must survive the promise boundary, got {error}",
        );
    });
}

#[test]
fn a_top_level_await_in_the_entry_itself_still_runs_before_the_factory() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The entry's promise has always been awaited by the host; this
        // pins that the surrounding rewrite did not break it. The
        // observable is ordering, not the value: the awaited line runs
        // before the factory exists.
        let host = load_in(
            &dir,
            r#"
                const order = [];
                order.push("before");
                await Promise.resolve();
                order.push("after");
                export default function (pi) {
                    pi.appendEntry("imported", { v: order.join(",") });
                }
            "#,
        )
        .await
        .expect("an entry with top-level await must load");

        assert_eq!(appended(&host), serde_json::json!({ "v": "before,after" }));
    });
}

// A template literal whose interpolation holds *another* template literal.
//
// Verbatim from `pi-rtk-optimizer/src/rtk-command-environment.ts:39`, the
// module the real-machine run reported as
// `failed to compile imported module: unsupported keyword: export`.
//
// `__pi_mask_source` blanks string and template bodies so `__pi_analyze_module`
// cannot mistake an `export` inside a string for a real one. The template
// branch read the outer template as flat text and stopped at the first
// unescaped backtick — the *inner* one — so the scan ran on past the end of
// the statement and blanked the real `export` on the next line. The analyzer
// then saw no top-level export, emitted no keyword-dropping edit, and the live
// `export` reached QuickJS.
//
// The failing shape is a statement whose value is wrong in both directions:
// over-masking hides code that has to be compiled, and under-masking would
// compile a string that only looks like a keyword. This pins the first.

const QUOTER: &str = r#"
    function quoteForShellEnv(value) {
        const normalizedValue = String(value);
        return `'${normalizedValue.replace(/'/g, `'\\''`)}'`;
    }
"#;

#[test]
fn a_nested_template_in_a_helper_does_not_hide_the_export_that_follows_it() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "helper.mjs",
            &format!(
                r#"{QUOTER}
                export function applyRtkCommandEnvironment(command) {{
                    return "export " + quoteForShellEnv(command);
                }}
            "#
            ),
        );

        let host = load_in(
            &dir,
            r#"
                import { applyRtkCommandEnvironment } from "./helper.mjs";
                export default function (pi) {
                    pi.appendEntry("imported", { v: applyRtkCommandEnvironment("echo hi") });
                }
            "#,
        )
        .await
        .expect("a nested template must not mask the export after it");

        assert_eq!(
            appended(&host),
            serde_json::json!({ "v": "export 'echo hi'" }),
            "the exported function has to run, not merely compile",
        );
    });
}

#[test]
fn a_nested_template_in_the_entry_itself_does_not_hide_the_default_export() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The same shape, carried by the entry body rather than by a
        // helper. Two carriers, two independent edit sites: a fix that only
        // touched one of them would leave the other compiling nothing.
        let host = load_in(
            &dir,
            &format!(
                r#"{QUOTER}
                export default function (pi) {{
                    pi.appendEntry("imported", {{ v: quoteForShellEnv("echo hi") }});
                }}
            "#
            ),
        )
        .await
        .expect("a nested template in the entry must not mask its default export");

        assert_eq!(appended(&host), serde_json::json!({ "v": "'echo hi'" }),);
    });
}

#[test]
fn an_interpolation_containing_an_object_literal_does_not_end_the_template_early() {
    rt().block_on(async {
        let dir = scratch_dir();
        // A second, independent mechanism behind the same statement: the
        // scan has to count braces, or the `}` that closes an object
        // literal inside `${…}` looks like the end of the interpolation.
        // `Map` construction and inline config objects are the common
        // shapes in the installed corpus.
        let host = load_in(
            &dir,
            r#"
                function render(options) {
                    return `prefix ${JSON.stringify({ label: options.label, n: 1 })} suffix`;
                }
                export default function (pi) {
                    pi.appendEntry("imported", { v: render({ label: "x" }) });
                }
            "#,
        )
        .await
        .expect("an object literal inside an interpolation must not end the template");

        assert_eq!(
            appended(&host),
            serde_json::json!({ "v": r#"prefix {"label":"x","n":1} suffix"# }),
        );
    });
}

// `export { default } from "./impl.mjs"` — the barrel an extension// package ships when its entry is nothing but a re-export.
//
// The entry body is `let __pi_default_export; …; return __pi_default_export;`
// and the re-export rewrite used to emit
// `const { default } = await __pi_import(spec);`, which never assigns
// that variable. The module loaded, the factory came back `undefined`,
// and `_pi_load_extension` reported it as "ESM extension must
// `export default` a factory function" — a message that blames the
// extension author for a rewrite gap. Two real installed entries are
// exactly this shape (`pi-background-tasks`,
// `@narumitw/pi-plan-mode`).

const REEXPORTED_FACTORY: &str =
    "export default function (pi) { pi.appendEntry(\"imported\", { from: \"impl\" }); }\n";

#[test]
fn a_re_exported_default_reaches_the_entry() {
    let rt = rt();
    rt.block_on(async {
        let dir = scratch_dir();
        write(&dir, "impl.mjs", REEXPORTED_FACTORY);
        let host = load_in(&dir, "export { default } from \"./impl.mjs\";\n")
            .await
            .expect("a re-exported default must reach the entry");
        assert_eq!(appended(&host), serde_json::json!({ "from": "impl" }));
    });
}

#[test]
fn a_local_binding_exported_as_default_reaches_the_entry() {
    let rt = rt();
    rt.block_on(async {
        let dir = scratch_dir();
        write(&dir, "impl.mjs", REEXPORTED_FACTORY);
        let host = load_in(
            &dir,
            "import factory from \"./impl.mjs\";\nexport { factory as default };\n",
        )
        .await
        .expect("a local alias exported as default must reach the entry");
        assert_eq!(appended(&host), serde_json::json!({ "from": "impl" }));
    });
}

#[test]
fn a_re_export_that_publishes_a_non_default_name_is_still_not_an_entry() {
    // The two shapes that do NOT publish `default`, and so must keep
    // failing. Without these, "make every `export {…}` specifier load"
    // would pass this file's other two tests while publishing modules
    // that have no factory to call.
    let rt = rt();
    rt.block_on(async {
        for source in [
            "export { default as factory } from \"./impl.mjs\";\n",
            "export * from \"./impl.mjs\";\n",
        ] {
            let dir = scratch_dir();
            write(&dir, "impl.mjs", REEXPORTED_FACTORY);
            let error = load_error(&dir, source).await;
            assert!(
                error.contains("must `export default` a factory function"),
                "expected the entry check to reject this shape, got: {error}\nfor: {source}",
            );
        }
    });
}

// ---------------------------------------------------------------------------
// The package root is the boundary, not the entry's own directory
// ---------------------------------------------------------------------------
//
// A package that ships its entry under `dist/extensions/` imports its own
// helpers from `dist/src/`, which is above the entry's directory and
// inside the package. Four real installed packages do exactly this
// (`pi-background-tasks`, `pi-typesafe`, `pi-dynamic-workflows`, …), so
// the entry-directory boundary rejected them for importing their own code.
//
// The fixture is a miniature of that shape:
//
//   pkg/src/helper.mjs            <- the helper
//   pkg/dist/extensions/index.mjs <- the entry
//   sibling/outside.mjs           <- above the package
//
// The three tests below pin the two roots as *different mechanisms*, not
// one with two error strings: an entry-directory root and a package root
// are different paths, and a widening that leaked one into the other would
// show up here.

/// Load an entry as a package extension, with the package root the
/// resolver would have handed the loader.
async fn load_in_package(
    entry: &Path,
    package_root: &Path,
    index_source: &str,
) -> Result<JsExtensionHost, String> {
    let host =
        JsExtensionHost::with_options(HostOptions::default().with_tool_context(ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: package_root.to_string_lossy().to_string(),
            project_trusted: true,
        }))
        .await
        .expect("host boots");
    std::fs::create_dir_all(entry.parent().expect("entry parent")).expect("create entry dir");
    std::fs::write(entry, index_source).expect("write entry");
    let mut entry_record = entry_for(entry);
    entry_record.package_root = Some(package_root.to_path_buf());
    host.load(entry_record, index_source)
        .await
        .map_err(|err| err.to_string())?;
    Ok(host)
}

/// Build the `pkg/` + `sibling/` fixture and hand back the entry path and
/// the package root.
fn package_fixture() -> (PathBuf, PathBuf, PathBuf) {
    let dir = scratch_dir();
    let pkg = dir.join("pkg");
    write(
        &pkg,
        "src/helper.mjs",
        r#"export const SECRET = "reached-through-the-package";"#,
    );
    write(
        &dir,
        "sibling/outside.mjs",
        r#"export const SECRET = "should-never-be-read";"#,
    );
    let entry = pkg.join("dist/extensions/index.mjs");
    (entry, pkg, dir)
}

#[test]
fn a_package_entry_may_import_a_helper_that_lives_above_the_entry_directory() {
    rt().block_on(async {
        let (entry, pkg, _dir) = package_fixture();
        let host = load_in_package(
            &entry,
            &pkg,
            r#"
                import { SECRET } from "../../src/helper.mjs";
                export default function (pi) { pi.appendEntry("imported", { v: SECRET }); }
            "#,
        )
        .await
        .expect("a package may import its own helper from anywhere inside itself");

        assert_eq!(
            appended(&host)["v"],
            serde_json::json!("reached-through-the-package"),
            "the helper's value must be the one that reached the entry, not a default",
        );
    });
}

#[test]
fn a_package_entry_that_reaches_above_the_package_root_is_still_refused() {
    rt().block_on(async {
        let (entry, pkg, _dir) = package_fixture();
        // From `<pkg>/dist/extensions/` this is `<dir>/sibling/outside.mjs`:
        // inside the scratch tree, outside the package.
        let error = match load_in_package(
            &entry,
            &pkg,
            r#"
                import { SECRET } from "../../../sibling/outside.mjs";
                export default function (pi) { pi.appendEntry("imported", { v: SECRET }); }
            "#,
        )
        .await
        {
            Ok(_) => panic!(
                "expected the package boundary to refuse this, but it loaded — \
                 the package root is not being enforced"
            ),
            Err(error) => error,
        };

        assert!(
            error.contains("outside the package directory"),
            "the refusal must name the *package* as the boundary, and only the \
             package-root branch produces that wording. A wider root would say \
             `extension` here, which is what this assertion exists to catch. Got: {error}",
        );
    });
}

#[test]
fn a_loose_entry_still_cannot_reach_above_its_own_directory_even_with_siblings_around() {
    rt().block_on(async {
        // Same directory shape as the package fixture, but armed with no
        // package root — a search-path walk hit or a `-e path`. The two
        // tests above would both pass if the roots were collapsed into one
        // mechanism; this is what says they are not.
        let dir = scratch_dir();
        write(
            &dir,
            "outside.mjs",
            r#"export const SECRET = "should-never-be-read";"#,
        );
        // The entry lives in a subdirectory, so the file above it is
        // genuinely above the entry's own directory — the shape the
        // entry-directory boundary exists to refuse.
        let loose = dir.join("loose");
        std::fs::create_dir_all(&loose).expect("create loose dir");
        let error = load_error(
            &loose,
            r#"
                import { SECRET } from "../outside.mjs";
                export default function (pi) { pi.appendEntry("imported", { v: SECRET }); }
            "#,
        )
        .await;

        assert!(
            error.contains("outside the extension directory"),
            "an extension the user placed as a loose file has no package to widen \
             to, so it keeps the entry-directory boundary. Got: {error}",
        );
    });
}

#[test]
fn a_search_path_walk_extension_cannot_reach_a_sibling_directory() {
    rt().block_on(async {
        // The path a loose extension actually takes: the walk finds the
        // file, `ExtensionSearchPaths::entry_for` builds the record, the
        // host loads it. `entry_for` hard-codes `package_root: None`, and
        // that `None` is the whole security property here — a search root
        // holding ten loose scripts is not a package, and treating it as
        // one would let any of them read the other nine.
        let root = scratch_dir();
        write(
            &root,
            "b/secret.mjs",
            r#"export const SECRET = "another-scripts-file";"#,
        );
        let entry_path = root.join("a/index.mjs");
        std::fs::create_dir_all(entry_path.parent().expect("entry parent"))
            .expect("create entry dir");
        let source = r#"
            import { SECRET } from "../b/secret.mjs";
            export default function (pi) { pi.appendEntry("imported", { v: SECRET }); }
        "#;
        std::fs::write(&entry_path, source).expect("write entry");

        let paths = pi_extensions::ExtensionSearchPaths {
            global: None,
            project: Some(root.clone()),
        };
        let found = paths
            .candidates()
            .into_iter()
            .find(|path| path == &entry_path)
            .expect("the walk must find the entry it just wrote");
        let record = paths.entry_for(&found);

        let host =
            JsExtensionHost::with_options(HostOptions::default().with_tool_context(ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: root.to_string_lossy().to_string(),
                project_trusted: true,
            }))
            .await
            .expect("host boots");

        let error = host
            .load(record.clone(), source)
            .await
            .map_err(|e| e.to_string())
            .expect_err("a loose script in a/ must not read a sibling directory b/");

        assert!(
            error.contains("outside the extension directory"),
            "the boundary for a walk-discovered extension is the entry's own \
             directory, not the search root. Giving the walk a package root \
             would let any script in a directory of scripts read the others. \
             Got: {error}",
        );

        // The record's own field is the reason, so say it too: an
        // assertion on the load error alone would also pass if the
        // containment check had been widened and the wording left alone.
        assert!(
            record.package_root.is_none(),
            "the search-path walk must not arm a package root: {record:?}",
        );
    });
}

// ---------------------------------------------------------------------------
// `with { type: "json" }`
//
// A real package in the corpus opens with
// `import packageJson from "../package.json" with { type: "json" };`
// (`@llmgates_api/pi-llmgates-provider/dist/catalog.js`). Before the clause
// was understood, the rewriter consumed only the specifier and left
// `with { … }` in statement position, so the whole module died with
// `Unexpected token '{'` — a message that names neither the clause nor the
// file. These tests pin both halves: the clause is consumed, and the module
// it names is a JSON *value* rather than a program.
// ---------------------------------------------------------------------------

#[test]
fn a_json_module_reaches_the_extension_as_a_value() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "package.json",
            r#"{"name":"json-pkg","version":"2.5.0","private":true,"nested":{"a":1}}"#,
        );

        let host = load_in(
            &dir,
            r#"
                import pkg from "./package.json" with { type: "json" };
                export default function (pi) {
                    pi.appendEntry("imported", { name: pkg.name, version: pkg.version });
                }
            "#,
        )
        .await
        .expect("a `with { type: \"json\" }` import must load");

        assert_eq!(
            appended(&host),
            serde_json::json!({ "name": "json-pkg", "version": "2.5.0" }),
        );
    });
}

#[test]
fn a_json_module_exposes_one_named_export_per_top_level_key() {
    // What `import { version } from "./package.json" with { type: "json" }`
    // means. Without the named exports every such import in the corpus
    // would have to reach through `.default`, which is not what the source
    // says.
    rt().block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "package.json",
            r#"{"name":"json-pkg","version":"2.5.0","private":true}"#,
        );

        let host = load_in(
            &dir,
            // `private` is a reserved word, so `import { private }` is a
            // SyntaxError in Node and cannot be written in the corpus; the
            // key is reached through the default export instead. `version`
            // is the spelling the corpus actually uses.
            r#"
                import pkg, { version } from "./package.json" with { type: "json" };
                export default function (pi) {
                    pi.appendEntry("imported", {
                        version,
                        private: pkg.private,
                        same: pkg.version === version,
                    });
                }
            "#,
        )
        .await
        .expect("named imports from a JSON module must load");

        assert_eq!(
            appended(&host),
            serde_json::json!({ "version": "2.5.0", "private": true, "same": true }),
        );
    });
}

#[test]
fn the_pre_standardisation_assert_spelling_is_the_same_clause() {
    // TypeScript still emits `assert { type: "json" }` for older targets.
    // Rejecting it would break the same packages over a spelling
    // difference that Node accepts.
    rt().block_on(async {
        let dir = scratch_dir();
        write(&dir, "data.json", r#"{"ok":true}"#);

        let host = load_in(
            &dir,
            r#"
                import data from "./data.json" assert { type: "json" };
                export default function (pi) { pi.appendEntry("imported", data); }
            "#,
        )
        .await
        .expect("an `assert { type: \"json\" }` import must load");

        assert_eq!(appended(&host), serde_json::json!({ "ok": true }));
    });
}

#[test]
fn a_json_module_may_be_imported_for_effects_alone() {
    rt().block_on(async {
        let dir = scratch_dir();
        write(&dir, "data.json", r#"{"unused":1}"#);

        load_in(
            &dir,
            r#"
                import "./data.json" with { type: "json" };
                export default function (pi) { pi.appendEntry("imported", { ok: true }); }
            "#,
        )
        .await
        .expect("a bare `with { type: \"json\" }` import must load");
    });
}

#[test]
fn a_json_array_has_no_named_exports() {
    // `[1, 2]` has no keys, so there is nothing to expose; the default is
    // still the value. This is the case that would throw if the named-export
    // loop assumed an object.
    rt().block_on(async {
        let dir = scratch_dir();
        write(&dir, "list.json", r#"[1, 2, 3]"#);

        let host = load_in(
            &dir,
            r#"
                import list from "./list.json" with { type: "json" };
                export default function (pi) { pi.appendEntry("imported", list); }
            "#,
        )
        .await
        .expect("a JSON array module must load");

        assert_eq!(appended(&host), serde_json::json!([1, 2, 3]));
    });
}

#[test]
fn a_json_module_that_is_not_json_fails_by_name() {
    // A JSON module is parsed as data, so a syntax error in it is a *parse*
    // error naming the specifier — not a `SyntaxError` from the JavaScript
    // compiler, which is what the reader would otherwise see and be misled
    // by.
    rt().block_on(async {
        let dir = scratch_dir();
        write(&dir, "broken.json", r#"{"unterminated":"#);

        let error = load_error(
            &dir,
            r#"
                import broken from "./broken.json" with { type: "json" };
                export default function (pi) { pi.appendEntry("imported", broken); }
            "#,
        )
        .await;

        assert!(
            error.contains("json parse") && error.contains("broken.json"),
            "the error must name the module and the failure, got: {error}",
        );
    });
}

#[test]
fn an_import_attribute_type_this_host_does_not_implement_is_named() {
    rt().block_on(async {
        let dir = scratch_dir();
        // A `.json` file, so the failure is the attribute and not the
        // file type: naming a `.txt` would be refused by the resolver
        // before the clause was ever read, and the reader would learn
        // nothing.
        write(&dir, "data.json", r#"{"a":1}"#);

        let error = load_error(
            &dir,
            r#"
                import data from "./data.json" with { type: "text" };
                export default function (pi) { pi.appendEntry("imported", data); }
            "#,
        )
        .await;

        assert!(
            error.contains("unsupported import attribute type") && error.contains("\"text\""),
            "the error must name the unsupported type, got: {error}",
        );
    });
}

#[test]
fn an_import_without_attributes_is_unaffected() {
    // The clause is optional; the ordinary spelling must keep working
    // exactly as before, including through the same code path.
    rt().block_on(async {
        let dir = scratch_dir();
        write(&dir, "helper.mjs", r#"export const VALUE = 7;"#);

        let host = load_in(
            &dir,
            r#"
                import { VALUE } from "./helper.mjs";
                export default function (pi) { pi.appendEntry("imported", { value: VALUE }); }
            "#,
        )
        .await
        .expect("an ordinary import must still load");

        assert_eq!(appended(&host), serde_json::json!({ "value": 7 }));
    });
}

#[test]
fn a_json_module_loads_with_or_without_the_attribute() {
    // The clause says what kind of module the specifier names; the file's
    // extension already says the same thing. Both spellings have to work,
    // because packages in the corpus use both and the extension is the only
    // signal available when the clause is absent.
    rt().block_on(async {
        let dir = scratch_dir();
        write(&dir, "data.json", r#"{"a":1}"#);

        let host = load_in(
            &dir,
            r#"
                import data from "./data.json";
                export default function (pi) { pi.appendEntry("imported", data); }
            "#,
        )
        .await
        .expect("a bare JSON import must load");

        assert_eq!(appended(&host), serde_json::json!({ "a": 1 }));
    });
}

// ---------------------------------------------------------------------------
// Names the wrapper injects
//
// The module body is compiled into a function whose parameters are
// `module`, `exports`, `pi`, `require`, `__pi_meta` and friends. A
// module that declares one of those at its top level used to be a parse
// error — a `const` in the same function body as a parameter of that
// name is a redeclaration — and that is not a construct any engine
// accepts. Bundled ESM is where it comes from: esbuild and rollup both
// open a file that needs Node's `require` inside ESM with
//
//     import { createRequire } from "node:module";
//     const require = createRequire(import.meta.url);
//
// which is the collision verbatim.
// ---------------------------------------------------------------------------

#[test]
fn a_top_level_binding_may_shadow_the_wrappers_require() {
    rt().block_on(async {
        let dir = scratch_dir();
        let host = load_in(
            &dir,
            r#"
                import { createRequire } from "node:module";
                const require = createRequire(import.meta.url);
                const platform = require("node:os").platform();
                export default function (pi) {
                    pi.appendEntry("imported", { platform: platform });
                }
            "#,
        )
        .await
        .expect("a module that declares its own `require` must load");

        // Not `typeof require === "function"` — the created require is the
        // thing that ran, so a real value came back from it.
        let got = appended(&host);
        assert!(
            got["platform"].is_string(),
            "the shadowed require must still work, got {got}"
        );
    });
}

#[test]
fn every_injected_name_may_be_shadowed_at_the_top_level() {
    rt().block_on(async {
        let dir = scratch_dir();
        // One declaration per injected name, all at the top level. The
        // point is that *none* of them is a parse error; the values are
        // only there so a silent mis-binding shows up as a wrong answer
        // rather than as a load that merely happened to succeed.
        let host = load_in(
            &dir,
            r#"
                const module = { tag: "shadow-module" };
                const exports = { tag: "shadow-exports" };
                const require = (spec) => "shadow-require:" + spec;
                const __pi_meta = { url: "shadow-meta" };
                const __pi_import = "shadow-import";
                const __pi_dynamic_import = "shadow-dynamic";
                const __pi_publish = "shadow-publish";
                export default function (pi) {
                    pi.appendEntry("imported", {
                        module: module.tag,
                        exports: exports.tag,
                        require: require("x"),
                        meta: __pi_meta.url,
                    });
                }
            "#,
        )
        .await
        .expect("shadowing every injected name must load");

        assert_eq!(
            appended(&host),
            serde_json::json!({
                "module": "shadow-module",
                "exports": "shadow-exports",
                "require": "shadow-require:x",
                "meta": "shadow-meta",
            }),
        );
    });
}

#[test]
fn a_helper_may_declare_its_own_require_and_its_own_module() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The relative-module path is a *different* wrapper from the
        // extension entry's, so fixing only the entry would leave every
        // helper in a bundle broken.
        write(
            &dir,
            "bundled.mjs",
            r#"
                const require = (spec) => "helper:" + spec;
                export const tag = require("node:path") + "/" + String(module === undefined);
            "#,
        );
        let host = load_in(
            &dir,
            r#"
                import { tag } from "./bundled.mjs";
                export default function (pi) {
                    pi.appendEntry("imported", { tag: tag });
                }
            "#,
        )
        .await
        .expect("a helper that declares `require` and reads `module` must load");

        // The helper's own `require` wins; `module` is the wrapper's, so
        // the injected CommonJS binding is still reachable from inside
        // the nested scope — that is the whole point of nesting rather
        // than renaming.
        assert_eq!(
            appended(&host),
            serde_json::json!({ "tag": "helper:node:path/false" }),
        );
    });
}

#[test]
fn a_commonjs_entry_still_reaches_its_own_arguments() {
    rt().block_on(async {
        let dir = scratch_dir();
        // The CommonJS path is deliberately *not* nested — see
        // `__pi_nested_module_scope` — because `arguments` in a CJS body
        // aliases the wrapper's parameters, and `arguments[1]` is how a
        // bundle reaches `exports` when it cannot see the name.
        let host = load_in(
            &dir,
            r#"
                // Evaluated in the module body, not inside the factory:
                // inside a function, `arguments` is that function's.
                const arg0IsModule = arguments[0] === module;
                const arg1IsExports = arguments[1] === exports;
                module.exports = function (pi) {
                    pi.appendEntry("imported", {
                        arg0IsModule: arg0IsModule,
                        arg1IsExports: arg1IsExports,
                        seesRequire: typeof require === "function",
                    });
                };
            "#,
        )
        .await
        .expect("a CommonJS entry must still load");

        assert_eq!(
            appended(&host),
            serde_json::json!({
                "arg0IsModule": true,
                "arg1IsExports": true,
                "seesRequire": true,
            }),
        );
    });
}

// ---------------------------------------------------------------------------
// `require` of an ES module
// ---------------------------------------------------------------------------

/// `require()` has to tell a CommonJS module's `module.exports` from an ES
/// module's namespace, and the only signal available is the rewriter's own
/// epilogue. Getting that wrong is silent: the host hands every module a
/// `module.exports = {}` pair so a CommonJS body runs unchanged, so an
/// unguarded check reads an ES module's fresh empty object as "this is a
/// CommonJS module" and unwraps its namespace to `{}`.
#[test]
fn requiring_an_es_module_returns_its_namespace_not_an_empty_exports_object() {
    let runtime = rt();
    runtime.block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "esm.mjs",
            "export const value = 'from-esm';\nexport function helper() { return 'helper'; }\n",
        );
        write(&dir, "cjs.cjs", "module.exports = { kind: 'cjs' };\n");
        write(
            &dir,
            "index.cjs",
            r#"
                const esm = require("./esm.mjs");
                const cjs = require("./cjs.cjs");
                module.exports = function (pi) {
                    pi.appendEntry("imported", {
                        esmValue: esm.value,
                        esmHelper: esm.helper(),
                        cjsKind: cjs.kind,
                    });
                };
            "#,
        );

        let index = dir.join("index.cjs");
        let source = std::fs::read_to_string(&index).expect("read index");
        let host =
            JsExtensionHost::with_options(HostOptions::default().with_tool_context(ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: dir.to_string_lossy().to_string(),
                project_trusted: true,
            }))
            .await
            .expect("host boots");
        host.load(entry_for(&index), &source)
            .await
            .expect("a CommonJS entry requiring an ES module must load");

        let data = appended(&host);
        assert_eq!(data["esmValue"], serde_json::json!("from-esm"), "{data}");
        assert_eq!(data["esmHelper"], serde_json::json!("helper"), "{data}");
        assert_eq!(data["cjsKind"], serde_json::json!("cjs"), "{data}");
    });
}

/// A `require` inside a function body is the shape the ecosystem actually
/// ships. `readable-stream` resolves `string_decoder` from inside
/// `Readable.prototype.setEncoding`; `graceful-fs` patches from inside
/// `patch()`.
///
/// Only a *top-level* `require` gets rewritten into
/// `await __pi_cjs_interop(await __pi_import(…))`, because a module body
/// is async and `await` is legal there. A nested one cannot be — the
/// wrapper's `require` is synchronous, exactly as Node's is — so it has to
/// find the module already in the cache. Nothing used to put it there,
/// and the call handed back the *promise* over the module instead: the
/// caller then read a property off a promise and found `undefined`,
/// several frames from the line that caused it.
#[test]
fn a_require_nested_in_a_function_body_yields_the_module_not_a_promise() {
    let runtime = rt();
    runtime.block_on(async {
        let dir = scratch_dir();
        write(
            &dir,
            "decoder.cjs",
            "module.exports = { StringDecoder: function (s) { return 'decoder:' + s; } };\n",
        );
        write(
            &dir,
            "index.cjs",
            r#"
                // The top-level form the rewriter handles.
                const eager = require("./decoder.cjs");
                // The nested form, resolved the first time it is called —
                // which is after the body has already started running.
                function decodeLater(text) {
                    return require("./decoder.cjs").StringDecoder(text);
                }
                module.exports = function (pi) {
                    const nested = decodeLater("abc");
                    pi.appendEntry("imported", {
                        eager: eager.StringDecoder("x"),
                        nested: nested,
                        nestedIsPromise: typeof decodeLater("y").then === "function",
                    });
                };
            "#,
        );

        let index = dir.join("index.cjs");
        let source = std::fs::read_to_string(&index).expect("read index");
        let host =
            JsExtensionHost::with_options(HostOptions::default().with_tool_context(ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: dir.to_string_lossy().to_string(),
                project_trusted: true,
            }))
            .await
            .expect("host boots");
        host.load(entry_for(&index), &source)
            .await
            .expect("a nested require must resolve to the module");

        let data = appended(&host);
        assert_eq!(data["eager"], serde_json::json!("decoder:x"), "{data}");
        assert_eq!(data["nested"], serde_json::json!("decoder:abc"), "{data}");
        assert_eq!(data["nestedIsPromise"], serde_json::json!(false), "{data}");
    });
}
