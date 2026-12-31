//! `node:async_hooks` — `AsyncLocalStorage` under a host with no async hooks.
//!
//! Node's `AsyncLocalStorage` is backed by V8 async-hooks callbacks. This shim
//! has no equivalent hook and cannot get one from pure JS, because `await`
//! performs its continuation through the intrinsic `%Promise.prototype%` and
//! never looks `then` up on the prototype — so the usual "patch `then`"
//! workaround cannot see an `await` at all.
//!
//! What is implemented instead is a stack discipline: `run(store, fn)` pushes,
//! calls `fn`, pops. That is exact for every read in the synchronous prefix of
//! `fn` and of anything `fn` calls before it suspends.
//!
//! These tests therefore pin two things, and the second matters as much as the
//! first. The positive half is the pattern real plugins use:
//! `@quintinshaw/pi-dynamic-workflows` reads its fan-out cancellation batch
//! "synchronously, while the ALS context of the caller is still active — i.e.
//! before suspending on the limiter below". The negative half pins the
//! limitation, so that the stack discipline cannot later be mistaken for full
//! Node fidelity — a read after an `await` yields `undefined`, which is a
//! missing store (a null check misses) rather than a wrong one (a sibling
//! context reading another's store).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::{json, Value};

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_async_hooks/{}-{name}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        Self(dir)
    }

    fn as_str(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn entry_at(id: &str, path: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: PathBuf::from(path),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

async fn host_with_cwd(cwd: &str) -> JsExtensionHost {
    JsExtensionHost::with_options(HostOptions {
        tool_context: ToolContext {
            mode: "print".to_string(),
            has_ui: false,
            cwd: cwd.to_string(),
            project_trusted: true,
        },
        ..HostOptions::default()
    })
    .await
    .expect("host")
}

/// Load `source` as an extension and call the single tool it registers,
/// returning the `details` object the tool produced.
fn probe(name: &str, source: &str) -> Value {
    let runtime = rt();
    runtime.block_on(async {
        let scratch = Scratch::new(name);
        let host = host_with_cwd(&scratch.as_str()).await;
        host.load(
            entry_at(name, &format!("/tmp/pi_async_hooks/{name}.mjs")),
            source,
        )
        .await
        .unwrap_or_else(|e| panic!("load {name}: {e}"));
        let outcome = host
            .execute_tool(name, &json!({}).to_string())
            .await
            .unwrap_or_else(|e| panic!("execute {name}: {e}"));
        assert!(!outcome.is_error, "{name} reported an error: {outcome:?}");
        outcome
            .details
            .unwrap_or_else(|| panic!("{name} returned no details"))
    })
}

/// The store binds the synchronous prefix, nests, and unwinds.
#[test]
fn run_binds_the_store_for_the_synchronous_prefix() {
    let d = probe(
        "sync",
        r#"
            import { AsyncLocalStorage } from "node:async_hooks";
            const als = new AsyncLocalStorage();
            export default function (pi) {
                pi.registerTool({
                    name: "sync",
                    label: "sync",
                    description: "AsyncLocalStorage probe (sync).",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        const outer = { name: "outer" };
                        const inner = { name: "inner" };
                        const seen = {};
                        seen.topLevel = als.getStore() === undefined;
                        seen.duringRun = als.run(outer, () => als.getStore().name);
                        seen.returnedValue = als.run(outer, () => 42);
                        seen.afterRun = als.getStore() === undefined;
                        seen.nested = als.run(outer, () =>
                            als.run(inner, () => als.getStore().name));
                        seen.outerAfterNested = als.run(outer, () => {
                            als.run(inner, () => {});
                            return als.getStore().name;
                        });
                        // A store is any value, including undefined and null.
                        seen.undefinedStore = als.run(undefined, () => als.getStore()) === undefined;
                        seen.nullStore = als.run(null, () => als.getStore() === null);
                        // Arguments are forwarded to the callback.
                        seen.args = als.run(outer, (a, b) => [als.getStore().name, a, b], "x", "y");
                        return { content: [{ type: "text", text: "ok" }], details: seen };
                    },
                });
            }
        "#,
    );

    assert_eq!(d["topLevel"], true, "no store outside any run");
    assert_eq!(d["duringRun"], "outer", "the store is visible inside run");
    assert_eq!(d["returnedValue"], 42, "run returns the callback's value");
    assert_eq!(d["afterRun"], true, "run unwinds");
    assert_eq!(d["nested"], "inner", "the innermost store wins");
    assert_eq!(
        d["outerAfterNested"], "outer",
        "the outer store is restored"
    );
    assert_eq!(
        d["undefinedStore"], true,
        "undefined is a legal store value"
    );
    assert_eq!(d["nullStore"], true, "null is a legal store value");
    assert_eq!(d["args"], json!(["outer", "x", "y"]), "args are forwarded");
}

/// The store survives the call, and does not outlive the awaited continuation.
///
/// This is the shape `@quintinshaw/pi-dynamic-workflows` uses: a fan-out whose
/// workers are async functions reading the store in their synchronous prefix,
/// before they suspend.
#[test]
fn the_store_reaches_async_callers_that_read_before_suspending() {
    let d = probe(
        "fanout",
        r#"
            import { AsyncLocalStorage } from "node:async_hooks";
            const als = new AsyncLocalStorage();
            export default function (pi) {
                pi.registerTool({
                    name: "fanout",
                    label: "fanout",
                    description: "AsyncLocalStorage probe (fanout).",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        // The real pattern: a cancellation batch object shared
                        // by a fan-out's workers, each of which is async.
                        const results = await als.run({ id: "batch" }, () =>
                            Promise.all(
                                [0, 1, 2].map(async (index) => {
                                    // Read before any await — this is the whole
                                    // contract, and the plugin documents it.
                                    const batch = als.getStore();
                                    await null;
                                    return { index, batchId: batch.id, afterAwait: als.getStore() };
                                }),
                            ),
                        );
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: { results, afterFanout: als.getStore() === undefined },
                        };
                    },
                });
            }
        "#,
    );

    assert_eq!(
        d["afterFanout"], true,
        "the stack is empty once run returns"
    );
    let results = d["results"].as_array().expect("array");
    assert_eq!(results.len(), 3);
    for (i, entry) in results.iter().enumerate() {
        assert_eq!(entry["index"], i);
        assert_eq!(
            entry["batchId"], "batch",
            "worker {i} must see the fan-out's store in its synchronous prefix"
        );
        assert!(
            entry["afterAwait"].is_null(),
            "worker {i} sees no store after awaiting — this is the documented \
             limitation, not Node fidelity: {entry}"
        );
    }
}

/// Sibling `run`s never observe each other's store.
///
/// The nested-workflow case is the reason this matters: parallel branches each
/// nest one level deep without a shared counter tripping the second one, which
/// only holds if an interleaved sibling cannot see the other's depth.
#[test]
fn sibling_runs_do_not_leak_into_each_other() {
    let d = probe(
        "siblings",
        r#"
            import { AsyncLocalStorage } from "node:async_hooks";
            const als = new AsyncLocalStorage();
            export default function (pi) {
                pi.registerTool({
                    name: "siblings",
                    label: "siblings",
                    description: "AsyncLocalStorage probe (siblings).",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        // Two fan-outs, interleaved by a barrier. Each reads its
                        // own depth synchronously and re-reads after resuming.
                        const depth = await als.run(0, async () => {
                            await null;
                            return 1;
                        });
                        const barrier = () => new Promise((r) => globalThis.setTimeout(r, 1));
                        const branch = async (base) => {
                            await barrier();
                            return als.run(base, async () => {
                                const atEntry = als.getStore();
                                await barrier();
                                return { atEntry, afterAwait: als.getStore() };
                            });
                        };
                        const [a, b] = await Promise.all([branch(10), branch(20)]);
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: { a, b, depth, afterAll: als.getStore() === undefined },
                        };
                    },
                });
            }
        "#,
    );

    assert_eq!(d["a"]["atEntry"], 10, "branch a keeps its own store");
    assert_eq!(d["b"]["atEntry"], 20, "branch b keeps its own store");
    assert!(d["a"]["afterAwait"].is_null(), "a: no store after await");
    assert!(d["b"]["afterAwait"].is_null(), "b: no store after await");
    assert_eq!(
        d["depth"], 1,
        "run forwards an async callback's resolved value"
    );
    assert_eq!(d["afterAll"], true, "the stack is empty at the end");
}

/// `enterWith` and `disable`, and the deliberate omission of the tracing API.
#[test]
fn enter_with_and_disable_manage_the_stack() {
    let d = probe(
        "enter",
        r#"
            import * as hooks from "node:async_hooks";
            export default function (pi) {
                pi.registerTool({
                    name: "enter",
                    label: "enter",
                    description: "AsyncLocalStorage probe (enter).",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        const als = new hooks.AsyncLocalStorage();
                        const seen = {};
                        als.enterWith("entered");
                        seen.afterEnter = als.getStore();
                        als.enterWith("entered2");
                        seen.afterSecondEnter = als.getStore();
                        als.disable();
                        seen.afterDisable = als.getStore() === undefined;
                        // disable() clears every enclosing run, matching Node.
                        als.run("outer", () => {
                            als.disable();
                            seen.outerAfterDisable = als.getStore() === undefined;
                        });
                        seen.stillUsable = als.run("again", () => als.getStore());
                        // The default export is the same module object the
                        // namespace's `default` binding names, but a real
                        // ESM *namespace* is a distinct object — Node
                        // reports `hooks.default === hooks` as false, and
                        // the shim's old "true" was an artefact of the
                        // namespace being the module object itself. The
                        // tracing *hook* API is absent rather than
                        // present-but-silent; the resource handle is not.
                        seen.hasDefault = hooks.default === hooks;
                        seen.defaultIsTheModule =
                            typeof hooks.default.AsyncLocalStorage === "function";
                        seen.createHook = typeof hooks.createHook;
                        seen.asyncResource = typeof hooks.AsyncResource;
                        return { content: [{ type: "text", text: "ok" }], details: seen };
                    },
                });
            }
        "#,
    );

    assert_eq!(d["afterEnter"], "entered");
    assert_eq!(d["afterSecondEnter"], "entered2", "enterWith stacks");
    assert_eq!(d["afterDisable"], true, "disable clears the stack");
    assert_eq!(
        d["outerAfterDisable"], true,
        "disable exits an enclosing run"
    );
    assert_eq!(
        d["stillUsable"], "again",
        "the instance works after disable"
    );
    // `hooks.default !== hooks` is what Node reports for a real ESM
    // namespace; the module object is reachable through `.default`.
    assert_eq!(d["hasDefault"], false);
    assert_eq!(d["defaultIsTheModule"], true);
    // `createHook` stays absent on purpose: a hook that silently never fires
    // makes a tracing extension report "observed nothing" instead of "nothing
    // observed". `AsyncResource` is a *function* now — its observable surface
    // (a resource identity, a scoped call, a bound callback) is real without
    // a hook registry, which is why it was implemented rather than left out
    // with `createHook`.
    assert_eq!(d["createHook"], "undefined", "omitted, not faked");
    assert_eq!(
        d["asyncResource"], "function",
        "the resource handle is real"
    );
}

/// The bare `async_hooks` specifier resolves to the same module object, and the
/// name stays reserved on the npm route.
#[test]
fn the_bare_specifier_resolves_to_the_same_module() {
    let d = probe(
        "bare",
        r#"
            import * as prefixed from "node:async_hooks";
            import * as bare from "async_hooks";
            import { AsyncLocalStorage as FromPrefixed } from "node:async_hooks";
            import { AsyncLocalStorage as FromBare } from "async_hooks";
            export default function (pi) {
                pi.registerTool({
                    name: "bare",
                    label: "bare",
                    description: "AsyncLocalStorage probe (bare).",
                    parameters: { type: "object", properties: {} },
                    execute: async () => ({
                        content: [{ type: "text", text: "ok" }],
                        details: {
                            sameObject: bare === prefixed,
                            sameClass: FromPrefixed === FromBare,
                        },
                    }),
                });
            }
        "#,
    );

    assert_eq!(d["sameObject"], true, "both spellings give one module");
    assert_eq!(d["sameClass"], true, "one AsyncLocalStorage class, not two");
}
