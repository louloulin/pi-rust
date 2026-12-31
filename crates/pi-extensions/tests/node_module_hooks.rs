//! `module.registerHooks` — the synchronous ESM hooks, running.
//!
//! The assertion is not "the name exists" — a stub would pass that. It is
//! that a registered `resolve` hook answers a specifier the host could not
//! resolve, and a `load` hook supplies source the host has never seen, with
//! the extension importing the result through the ordinary `import()`
//! machinery.
//!
//! That path is the whole point of the feature and the reason it was worth
//! establishing: `Resolver::resolve` and `Loader::load` are handed the
//! engine's `Ctx` by rquickjs, so a hook *can* be called from inside module
//! resolution — the earlier note in `runtime/loader.rs` that claimed
//! otherwise was wrong, and the trait signature is what settles it.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost, ToolContext};
use serde_json::json;

static SCRATCH_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

/// A unique scratch directory, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let unique = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pi_module_hooks/{}-{name}-{unique}",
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

/// Load one extension and run its tool, returning the tool's `details`.
fn probe(name: &str, source: &str) -> serde_json::Value {
    // The entry module's own directory is the root a relative import inside
    // it is confined to, and one test writes a dependency there.
    std::fs::create_dir_all("/tmp/pi_module_hooks").expect("create the entry directory");
    rt().block_on(async {
        let scratch = Scratch::new(name);
        let host = JsExtensionHost::with_options(HostOptions {
            tool_context: ToolContext {
                mode: "print".to_string(),
                has_ui: false,
                cwd: scratch.as_str(),
                project_trusted: true,
            },
            ..HostOptions::default()
        })
        .await
        .expect("host");
        host.load(
            ExtensionEntry {
                source: PathBuf::from(format!("/tmp/pi_module_hooks/{name}.mjs")),
                id: name.to_string(),
                label: None,
                package_root: None,
            },
            source,
        )
        .await
        .expect("load probe extension");
        let outcome = host
            .execute_tool(name, &json!({ "dir": scratch.as_str() }).to_string())
            .await
            .expect("execute probe");
        assert!(!outcome.is_error, "{outcome:?}");
        outcome.details.expect("details")
    })
}

/// A `resolve` hook answers a specifier, and a `load` hook supplies its
/// source — both through the real import machinery.
#[test]
fn a_registered_hook_answers_a_specifier_and_its_source() {
    let details = probe(
        "module_hooks_round_trip",
        r#"
            import { registerHooks } from "node:module";

            export default function (pi) {
                pi.registerTool({
                    name: "module_hooks_round_trip",
                    label: "module hooks",
                    description: "imports through a registered hook",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        const seen = { resolve: [], load: [] };
                        registerHooks({
                            resolve(specifier, context) {
                                seen.resolve.push(specifier);
                                if (specifier === "virtual:greeting") {
                                    return { url: "virtual:greeting", format: "module" };
                                }
                                // Returning undefined falls through to the
                                // host's own resolution, which is node's
                                // contract for a hook that does not care.
                                return undefined;
                            },
                            load(url, context) {
                                seen.load.push(url);
                                if (url === "virtual:greeting") {
                                    return {
                                        source: "export const greeting = 'from the hook';",
                                        format: "module",
                                    };
                                }
                                return undefined;
                            },
                        });

                        const hooked = await import("virtual:greeting");
                        // A specifier the hook declines still resolves the
                        // ordinary way, which is what proves the hook is
                        // *consulted* rather than replacing resolution.
                        const ordinary = await import("node:path");

                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                greeting: hooked.greeting,
                                fallThrough: typeof ordinary.join === "function",
                                resolves: seen.resolve,
                                loads: seen.load,
                            },
                        };
                    },
                });
            }
            "#,
    );

    assert_eq!(
        details["greeting"],
        json!("from the hook"),
        "the load hook's source is what the import evaluated: {details}"
    );
    assert_eq!(
        details["fallThrough"],
        json!(true),
        "a specifier the hook declines still resolves normally: {details}"
    );
    assert!(
        details["resolves"]
            .as_array()
            .expect("resolves")
            .iter()
            .any(|value| value == "virtual:greeting"),
        "the resolve hook saw the specifier: {details}"
    );
    assert!(
        details["loads"]
            .as_array()
            .expect("loads")
            .iter()
            .any(|value| value == "virtual:greeting"),
        "the load hook saw the url the resolver answered: {details}"
    );
}

/// An async hook is refused by name, because this loader's callback is
/// synchronous — the divergence `module.register` (which awaits its hooks on
/// a separate thread) is absent for.
#[test]
fn an_async_hook_is_refused_rather_than_silently_dropped() {
    let details = probe(
        "module_hooks_async",
        r#"
            import { registerHooks } from "node:module";

            export default function (pi) {
                pi.registerTool({
                    name: "module_hooks_async",
                    label: "module hooks async",
                    description: "refuses an async hook",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        let refused = null;
                        try {
                            registerHooks({ resolve: async (specifier) => ({ url: specifier }) });
                        } catch (error) {
                            refused = { name: error.name, message: error.message };
                        }
                        let badArgument = null;
                        try {
                            registerHooks(null);
                        } catch (error) {
                            badArgument = error.name;
                        }
                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: { refused, badArgument },
                        };
                    },
                });
            }
            "#,
    );

    assert_eq!(details["refused"]["name"], json!("TypeError"), "{details}");
    assert!(
        details["refused"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("async function"),
        "the refusal names the reason: {details}"
    );
    assert_eq!(details["badArgument"], json!("TypeError"), "{details}");
}

/// The chained-hook shape `pi-subagents` writes: a `file://` URL for the
/// alias it owns, and `nextResolve` for everything else.
///
/// Both halves are load-bearing. The URL half is node's documented answer
/// form and has to reach the file it names; the chain half is how a hook
/// says "not mine" without reimplementing resolution, and a host that
/// dropped it would break every hook that falls through — which is what
/// this package does on every unrelated import.
#[test]
fn a_hook_chains_with_next_resolve_and_answers_a_file_url() {
    let details = probe(
        "module_hooks_chain",
        r#"
            import { registerHooks } from "node:module";
            import { writeFileSync } from "node:fs";
            import { pathToFileURL } from "node:url";
            import path from "node:path";

            export default function (pi) {
                pi.registerTool({
                    name: "module_hooks_chain",
                    label: "module hooks chain",
                    description: "aliases one specifier and chains the rest",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        // Next to the entry module, so the relative import
                        // below is inside the importing file's own root.
                        const target = path.join(import.meta.dirname, "aliased.mjs");
                        writeFileSync(target, "export const source = 'from the alias target';\n");

                        const chained = [];
                        registerHooks({
                            resolve(specifier, context, nextResolve) {
                                if (specifier === "alias:dep") {
                                    // node's shape for "I answered this one".
                                    return { url: pathToFileURL(target).href, shortCircuit: true };
                                }
                                chained.push(specifier);
                                return nextResolve(specifier, context);
                            },
                        });

                        const aliased = await import("alias:dep");
                        const ordinary = await import("node:path");
                        // The same file by its path: if the URL and the path
                        // named two modules, this object would not be the one
                        // the hook's URL answered with.
                        const relative = await import("./aliased.mjs");

                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                aliased: aliased.source,
                                relative: relative.source,
                                sameModule: aliased === relative,
                                fallThrough: typeof ordinary.join === "function",
                                chained,
                            },
                        };
                    },
                });
            }
            "#,
    );

    assert_eq!(
        details["aliased"],
        json!("from the alias target"),
        "a file:// URL answered by the hook named the file that loaded: {details}"
    );
    assert_eq!(
        details["relative"],
        json!("from the alias target"),
        "the path spelling of the same file loads: {details}"
    );
    assert_eq!(
        details["sameModule"],
        json!(true),
        "the URL and the path name one module, not two: {details}"
    );
    assert_eq!(
        details["fallThrough"],
        json!(true),
        "a specifier the hook chained still resolves: {details}"
    );
    assert!(
        details["chained"]
            .as_array()
            .expect("chained")
            .iter()
            .any(|value| value == "node:path"),
        "the chain was used for the specifier the hook did not own: {details}"
    );
}

/// A `load` hook that defers with `nextLoad` leaves the default loader to
/// answer — the mirror of the `resolve` chain, and the shape a hook that
/// only wants to rewrite *some* URLs writes.
#[test]
fn a_load_hook_that_defers_gets_the_default_source() {
    let details = probe(
        "module_hooks_load_chain",
        r#"
            import { registerHooks } from "node:module";

            export default function (pi) {
                pi.registerTool({
                    name: "module_hooks_load_chain",
                    label: "module hooks load chain",
                    description: "defers a load to the default loader",
                    parameters: { type: "object", properties: {} },
                    execute: async () => {
                        const deferred = [];
                        registerHooks({
                            // The `resolve` half is what gives `virtual:one`
                            // the URL the `load` half recognizes: a bare
                            // specifier this host cannot resolve is answered
                            // with a stub *name*, and a load hook keyed on
                            // the specifier would never see it. node's own
                            // hooks see the same thing — the resolved URL.
                            resolve(specifier, context, nextResolve) {
                                if (specifier === "virtual:one") {
                                    return { url: "virtual:one", format: "module" };
                                }
                                return nextResolve(specifier, context);
                            },
                            load(url, context, nextLoad) {
                                if (url === "virtual:one") {
                                    return { source: "export const one = 1;", format: "module" };
                                }
                                deferred.push(url);
                                return nextLoad(url, context);
                            },
                        });

                        const one = await import("virtual:one");
                        const ordinary = await import("node:path");

                        return {
                            content: [{ type: "text", text: "ok" }],
                            details: {
                                one: one.one,
                                fallThrough: typeof ordinary.join === "function",
                                deferred,
                            },
                        };
                    },
                });
            }
            "#,
    );

    assert_eq!(details["one"], json!(1), "{details}");
    assert_eq!(
        details["fallThrough"],
        json!(true),
        "a URL the hook chained is loaded by the default loader: {details}"
    );
    assert!(
        details["deferred"]
            .as_array()
            .expect("deferred")
            .iter()
            .any(|value| value == "node:path"),
        "the chain was used for the URL the hook did not own: {details}"
    );
}
