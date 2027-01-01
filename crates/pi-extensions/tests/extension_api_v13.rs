//! Upstream v1.3.0 `ExtensionAPI` additions: `pi.getSettings`, `pi.registerToolRenderer`,
//! `pi.registerMcpServer` family, `pi.registerVirtualModel` family, `ctx.tools` /
//! `ctx.executeTool`, `ProviderConfig.classifiers` / `.images` / model `promptCache`, and the
//! `project_trust` event.
//!
//! Each test loads a real extension through the real `load()` and reads the answer back through
//! the host method a driver would call, never through a shim-internal value.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use pi_extensions::{
    BuiltinToolDefinition, ExtensionEntry, HostOptions, JsExtensionHost, NestedToolOutcome,
    NestedToolRunner, ToolContext, ToolRender, ToolRenderSlot,
};
use pi_protocol::ExtensionEvent;
use serde_json::{json, Value};

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

fn entry(id: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: PathBuf::from(format!("/tmp/pi_extensions_test/{id}.js")),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

fn options() -> HostOptions {
    HostOptions::default().with_tool_context(ToolContext {
        mode: "print".into(),
        has_ui: false,
        cwd: std::env::temp_dir().display().to_string(),
        project_trusted: true,
    })
}

async fn host() -> JsExtensionHost {
    JsExtensionHost::with_options(options())
        .await
        .expect("host boots")
}

/// Run the registered tool `name` and parse the JSON its first text block holds.
async fn run_json_tool(host: &JsExtensionHost, name: &str, id: &str) -> Value {
    let outcome = host
        .execute_tool_with_id(name, "{}", id)
        .await
        .expect("tool runs");
    assert!(!outcome.is_error, "{outcome:?}");
    let text = match serde_json::to_value(&outcome.content[0]).unwrap()["text"].as_str() {
        Some(text) => text.to_string(),
        None => panic!("no text block in {outcome:?}"),
    };
    serde_json::from_str(&text).unwrap_or_else(|_| panic!("not JSON: {text}"))
}

// ---------------------------------------------------------------------------
// getSettings
// ---------------------------------------------------------------------------

#[test]
fn get_settings_returns_a_detached_copy() {
    rt().block_on(async {
        let host = host().await;
        host.load(
            entry("settings"),
            r#"
            module.exports = function (pi) {
                pi.registerTool({
                    name: "probe", label: "probe", description: "d",
                    parameters: { type: "object" },
                    execute: async () => {
                        const a = pi.getSettings();
                        a.__marker = 1;
                        const b = pi.getSettings();
                        return { content: [{ type: "text", text: JSON.stringify({
                            isObject: a !== null && typeof a === "object",
                            detached: b.__marker === undefined,
                        }) }] };
                    },
                });
            };
            "#,
        )
        .await
        .expect("load");
        let answer = run_json_tool(&host, "probe", "c1").await;
        assert_eq!(answer, json!({"isObject": true, "detached": true}));
    });
}

// ---------------------------------------------------------------------------
// registerToolRenderer
// ---------------------------------------------------------------------------

#[test]
fn tool_renderer_resolvers_chain_in_load_order_and_reach_unregistered_tools() {
    rt().block_on(async {
        let host = host().await;
        host.load(
            entry("renderers"),
            r#"
            module.exports = function (pi) {
                pi.registerTool({
                    name: "widget", label: "w", description: "d",
                    parameters: { type: "object" },
                    execute: async () => ({ content: [] }),
                    renderCall: (args, theme) => ({ render: () => ["OWN widget"] }),
                });
                // First resolver: answers for `bash` (not a registered tool), defers otherwise.
                pi.registerToolRenderer((toolName, next) => {
                    if (toolName !== "bash") return next();
                    return { renderShell: "self", renderCall: () => ({ render: () => ["RESOLVED bash"] }) };
                });
                // Second resolver: wraps whatever the rest of the chain would use.
                pi.registerToolRenderer((toolName, next) => {
                    const rest = next();
                    if (toolName !== "widget" || !rest) return rest;
                    return { ...rest, renderCall: (a, t, c) => ({ render: (w) => ["WRAPPED"].concat(rest.renderCall(a, t, c).render(w)) }) };
                });
            };
            "#,
        )
        .await
        .expect("load");
        assert_eq!(host.tool_renderer_resolver_count().await, 2);
        let context = json!({"toolCallId": "c1", "cwd": "/tmp"});

        let ToolRender::Rendered { component, shell } = host
            .render_tool("bash", ToolRenderSlot::Call, &Value::Null, &context)
            .await
        else {
            panic!("a resolver must be able to render a tool that is not registered");
        };
        assert_eq!(shell, pi_extensions::ToolRenderShell::SelfRender);
        assert_eq!(component.render(40).await.lines, vec!["RESOLVED bash".to_string()]);

        let ToolRender::Rendered { component, .. } = host
            .render_tool("widget", ToolRenderSlot::Call, &Value::Null, &context)
            .await
        else {
            panic!("widget renders");
        };
        assert_eq!(
            component.render(40).await.lines,
            vec!["WRAPPED".to_string(), "OWN widget".to_string()]
        );

        // A tool nothing answers for keeps the host's own rendering.
        assert!(matches!(
            host.render_tool("read", ToolRenderSlot::Call, &Value::Null, &context)
                .await,
            ToolRender::NotRegistered { .. }
        ));
    });
}

// ---------------------------------------------------------------------------
// MCP servers
// ---------------------------------------------------------------------------

#[test]
fn mcp_registration_validates_attributes_and_enforces_ownership() {
    rt().block_on(async {
        let host = host().await;
        host.load(
            entry("mcp-a"),
            r#"
            module.exports = function (pi) {
                pi.registerMcpServer("docs", { url: "https://mcp.example.com/docs", exposure: "codemode-deferred" });
                pi.registerMcpServer("local", { command: "node", args: ["server.js"] });
                const errors = [];
                const attempt = (name, config) => { try { pi.registerMcpServer(name, config); } catch (e) { errors.push(e.message); } };
                attempt("bad name!", { url: "https://x.example" });
                // Upstream treats an entry with a url as an http server and ignores the rest.
                attempt("both", { url: "https://x.example", command: "node" });
                attempt("needs-one", { description: "neither url nor command" });
                attempt("sse", { type: "sse", url: "https://x.example" });
                attempt("exp", { url: "https://x.example", exposure: "weird" });
                attempt("my-docs", { url: "https://x.example" });
                attempt("docs_b", { url: "https://x.example" });
                attempt("docs-b", { url: "https://x.example" });
                globalThis.__errors = errors;
                pi.registerTool({
                    name: "errors", label: "e", description: "d", parameters: { type: "object" },
                    execute: async () => ({ content: [{ type: "text", text: JSON.stringify({ errors: globalThis.__errors, listed: pi.getMcpServers().map((s) => s.name) }) }] }),
                });
            };
            "#,
        )
        .await
        .expect("load a");
        host.load(
            entry("mcp-b"),
            r#"
            module.exports = function (pi) {
                try { pi.registerMcpServer("docs", { url: "https://other.example" }); globalThis.__takeover = "allowed"; }
                catch (e) { globalThis.__takeover = e.message; }
                // Another extension may not remove it either.
                pi.unregisterMcpServer("local");
                pi.registerTool({
                    name: "takeover", label: "t", description: "d", parameters: { type: "object" },
                    execute: async () => ({ content: [{ type: "text", text: JSON.stringify(globalThis.__takeover) }] }),
                });
            };
            "#,
        )
        .await
        .expect("load b");

        let a = run_json_tool(&host, "errors", "c1").await;
        let errors: Vec<String> = a["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e.as_str().unwrap().to_string())
            .collect();
        assert!(errors[0].contains("invalid server name"), "{errors:?}");
        assert!(errors[1].contains("needs either"), "{errors:?}");
        assert!(errors[2].contains("legacy SSE"), "{errors:?}");
        assert!(errors[3].contains("exposure must be one of"), "{errors:?}");
        assert!(errors[4].contains("conflicts with registered server"), "{errors:?}");
        assert_eq!(errors.len(), 5, "`both` / `my-docs` / `docs_b` are accepted: {errors:?}");
        let takeover = run_json_tool(&host, "takeover", "c2").await;
        assert!(
            takeover.as_str().unwrap().contains("already registered by extension"),
            "{takeover}"
        );

        let servers = host.registered_mcp_servers().await;
        let docs = servers.iter().find(|s| s.name == "docs").expect("docs");
        assert_eq!(docs.extension_path, "mcp-a");
        // The alias resolved to its current name.
        assert_eq!(docs.config["exposure"], "codemode");
        assert!(servers.iter().any(|s| s.name == "local"), "other extensions cannot unregister");
        // `docs_b` then `docs-b` share a namespace: the second is rejected.
        assert!(servers.iter().any(|s| s.name == "docs_b"));
        assert!(!servers.iter().any(|s| s.name == "docs-b"));
    });
}

// ---------------------------------------------------------------------------
// Virtual models
// ---------------------------------------------------------------------------

#[test]
fn virtual_models_register_route_and_unregister() {
    rt().block_on(async {
        let host = host().await;
        host.load(
            entry("router"),
            r#"
            module.exports = function (pi) {
                pi.registerVirtualModel({
                    provider: "pi-router", id: "auto", name: "Auto",
                    thinkingLevels: ["off", "high"], contextWindow: 200000,
                    route(request, ctx) {
                        return {
                            model: { id: "claude", provider: "anthropic", api: "anthropic-messages" },
                            thinkingLevel: request.thinkingLevel,
                            state: { n: ((request.state && request.state.n) || 0) + 1, cwdSeen: typeof ctx.cwd },
                        };
                    },
                });
                pi.registerVirtualModel({ provider: "pi-router", id: "boom", name: "Boom", route() { throw new Error("router exploded"); } });
                pi.registerVirtualModel({ provider: "pi-router", id: "gone", name: "Gone", route() { return { model: {}, thinkingLevel: "off" }; } });
                pi.unregisterVirtualModel("pi-router", "gone");
                try { pi.registerVirtualModel({ provider: "p", id: "x", name: "X", route() {}, thinkingLevels: ["extreme"] }); }
                catch (e) { globalThis.__bad = e.message; }
            };
            "#,
        )
        .await
        .expect("load");

        let models = host.registered_virtual_models().await;
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["auto", "boom"]);
        assert_eq!(models[0].thinking_levels.as_deref(), Some(&["off".to_string(), "high".to_string()][..]));
        assert_eq!(models[0].context_window, Some(200000));
        assert_eq!(models[0].extension_path, "router");

        let request = json!({"model": {"id": "auto"}, "thinkingLevel": "high", "reason": "user", "state": {"n": 4}, "messages": []});
        let route = host
            .route_virtual_model("pi-router", "auto", &request)
            .await
            .expect("route");
        assert_eq!(route["model"]["id"], "claude");
        assert_eq!(route["thinkingLevel"], "high");
        assert_eq!(route["state"], json!({"n": 5, "cwdSeen": "string"}));

        let error = host
            .route_virtual_model("pi-router", "boom", &request)
            .await
            .unwrap_err();
        assert!(error.contains("router exploded"), "{error}");
        let error = host
            .route_virtual_model("pi-router", "gone", &request)
            .await
            .unwrap_err();
        assert!(error.contains("not registered"), "{error}");
    });
}

// ---------------------------------------------------------------------------
// ctx.tools / ctx.executeTool
// ---------------------------------------------------------------------------

/// Stands in for the coding agent's pipeline: lists one fixed tool plus every tool of the host
/// it is bound to, and runs nested calls by calling that host back, the way the real executor
/// reaches an extension tool.
struct LoopbackRunner {
    host: OnceLock<JsExtensionHost>,
}

impl NestedToolRunner for LoopbackRunner {
    fn tools(&self) -> Vec<BuiltinToolDefinition> {
        vec![BuiltinToolDefinition {
            name: "echo".into(),
            label: "Echo".into(),
            description: "echoes".into(),
            parameters: json!({"type": "object"}),
        }]
    }

    fn run<'a>(
        &'a self,
        caller_id: String,
        name: String,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = NestedToolOutcome> + Send + 'a>> {
        Box::pin(async move {
            let id = format!("{caller_id}/1");
            if name == "echo" {
                return NestedToolOutcome {
                    tool_call_id: id,
                    content: vec![json!({"type": "text", "text": format!("echo:{args}")})],
                    is_error: false,
                    details: Some(json!({"nested": true})),
                    duration_ms: Some(3),
                };
            }
            let host = self.host.get().expect("bound");
            match host
                .execute_tool_with_id(&name, &args.to_string(), &id)
                .await
            {
                Ok(outcome) => NestedToolOutcome {
                    tool_call_id: id,
                    content: outcome
                        .content
                        .iter()
                        .map(|c| serde_json::to_value(c).unwrap())
                        .collect(),
                    is_error: outcome.is_error,
                    details: outcome.details,
                    duration_ms: None,
                },
                Err(error) => NestedToolOutcome {
                    tool_call_id: id,
                    content: vec![json!({"type": "text", "text": error.to_string()})],
                    is_error: true,
                    ..NestedToolOutcome::default()
                },
            }
        })
    }
}

const NESTED_EXTENSION: &str = r#"
    module.exports = function (pi) {
        pi.registerTool({
            name: "inner", label: "inner", description: "d", parameters: { type: "object" },
            execute: async (id, params) => ({ content: [{ type: "text", text: "inner saw " + id + " " + JSON.stringify(params) }] }),
        });
        pi.registerTool({
            name: "outer", label: "outer", description: "d", parameters: { type: "object" },
            execute: async (id, params, signal, onUpdate, ctx) => {
                const listed = ctx.tools.map((t) => t.name);
                const echo = await ctx.executeTool("echo", { a: 1 });
                const inner = await ctx.executeTool("inner", { b: 2 });
                const aborted = new AbortController();
                aborted.abort();
                const cancelled = await ctx.executeTool("echo", {}, { signal: aborted.signal });
                return { content: [{ type: "text", text: JSON.stringify({
                    listed,
                    echo: { id: echo.toolCall.id, text: echo.result.content[0].text, isError: echo.isError, details: echo.result.details, durationMs: echo.durationMs },
                    inner: { id: inner.toolCall.id, text: inner.result.content[0].text, isError: inner.isError },
                    cancelled: cancelled.isError,
                }) }] };
            },
        });
    };
"#;

#[test]
fn execute_tool_runs_through_the_host_pipeline_including_reentry_into_js_tools() {
    rt().block_on(async {
        let runner = Arc::new(LoopbackRunner {
            host: OnceLock::new(),
        });
        let host = JsExtensionHost::with_options(options().with_nested_tool_runner(runner.clone()))
            .await
            .expect("host boots");
        runner.host.set(host.clone()).ok();
        host.load(entry("nested"), NESTED_EXTENSION)
            .await
            .expect("load");

        let answer = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            run_json_tool(&host, "outer", "call-9"),
        )
        .await
        .expect("a nested call back into a JS tool must not deadlock");
        assert_eq!(answer["listed"], json!(["echo"]));
        assert_eq!(answer["echo"]["id"], "call-9/1");
        assert_eq!(answer["echo"]["text"], "echo:{\"a\":1}");
        assert_eq!(answer["echo"]["isError"], false);
        assert_eq!(answer["echo"]["details"], json!({"nested": true}));
        assert_eq!(answer["echo"]["durationMs"], 3);
        assert_eq!(answer["inner"]["id"], "call-9/1");
        assert_eq!(answer["inner"]["text"], "inner saw call-9/1 {\"b\":2}");
        assert_eq!(answer["cancelled"], true);
    });
}

#[test]
fn execute_tool_without_a_runner_answers_an_error_outcome_instead_of_rejecting() {
    rt().block_on(async {
        let host = host().await;
        host.load(
            entry("no-runner"),
            r#"
            module.exports = function (pi) {
                pi.registerTool({
                    name: "probe", label: "p", description: "d", parameters: { type: "object" },
                    execute: async (id, params, signal, onUpdate, ctx) => {
                        const outcome = await ctx.executeTool("anything", {});
                        return { content: [{ type: "text", text: JSON.stringify({ tools: ctx.tools.length, isError: outcome.isError }) }] };
                    },
                });
                pi.on("session_start", (event, ctx) => {
                    globalThis.__eventCtxHasExecute = typeof ctx.executeTool;
                });
            };
            "#,
        )
        .await
        .expect("load");
        let answer = run_json_tool(&host, "probe", "c1").await;
        assert_eq!(answer, json!({"tools": 0, "isError": true}));
    });
}

// ---------------------------------------------------------------------------
// ProviderConfig: classifiers / images / promptCache
// ---------------------------------------------------------------------------

#[test]
fn provider_classifiers_and_images_are_recorded_and_served_by_the_model_registry() {
    rt().block_on(async {
        let host = host().await;
        host.load(
            entry("providers"),
            r#"
            module.exports = function (pi) {
                pi.registerProvider("my-judge", {
                    classifiers: { "my-classify": { classify: async (model, context) => ({
                        api: "my-classify", provider: model.provider, model: model.id,
                        answers: { ok: { type: "bool", probability: 0.75 } }, stopReason: "stop", timestamp: 1,
                    }) } },
                    images: { "my-images": { generateImages: async (model) => ({
                        api: "my-images", provider: model.provider, model: model.id, output: [], stopReason: "stop", timestamp: 2,
                    }) } },
                });
                pi.registerTool({
                    name: "probe", label: "p", description: "d", parameters: { type: "object" },
                    execute: async (id, params, signal, onUpdate, ctx) => {
                        const ok = await ctx.modelRegistry.classify({ provider: "my-judge", api: "my-classify", id: "m" }, { state: {}, questions: {} });
                        const builtin = await ctx.modelRegistry.classify({ provider: "other", api: "typesafe-system-one", id: "m" }, { state: {}, questions: {} });
                        const image = await ctx.modelRegistry.generateImages({ provider: "my-judge", api: "my-images", id: "i" }, { messages: [] });
                        let badShape = "no error";
                        try { pi.registerProvider("broken", { classifiers: { x: {} } }); } catch (e) { badShape = e.message; }
                        return { content: [{ type: "text", text: JSON.stringify({
                            ok: ok.answers.ok.probability, builtinStop: builtin.stopReason, builtinMessage: builtin.errorMessage,
                            imageStop: image.stopReason, badShape,
                        }) }] };
                    },
                });
            };
            "#,
        )
        .await
        .expect("load");
        let apis = host.registered_provider_apis("my-judge").await;
        assert_eq!(apis.classifiers, ["my-classify"]);
        assert_eq!(apis.images, ["my-images"]);
        assert_eq!(
            host.registered_provider_apis("unknown").await,
            pi_extensions::RegisteredProviderApis::default()
        );

        let answer = run_json_tool(&host, "probe", "c1").await;
        assert_eq!(answer["ok"], 0.75);
        assert_eq!(answer["builtinStop"], "error");
        assert!(answer["builtinMessage"].as_str().unwrap().contains("No classifier implementation"));
        assert_eq!(answer["imageStop"], "stop");
        assert!(answer["badShape"].as_str().unwrap().contains("must define classify()"));
    });
}

#[test]
fn model_prompt_cache_is_validated_and_readable_from_the_registration() {
    rt().block_on(async {
        let host = host().await;
        host.load(
            entry("cache"),
            r#"
            module.exports = function (pi) {
                pi.registerProvider("cached", {
                    baseUrl: "https://llm.example/v1", apiKey: "k", api: "openai-completions",
                    models: [
                        { id: "warm", name: "Warm", reasoning: false, input: ["text"], cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
                          contextWindow: 1000, maxTokens: 100, promptCache: { short: 300, long: 3600 } },
                        { id: "cold", name: "Cold", reasoning: false, input: ["text"], cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
                          contextWindow: 1000, maxTokens: 100 },
                    ],
                });
                try {
                    pi.registerProvider("bad-cache", {
                        baseUrl: "https://llm.example/v1", apiKey: "k", api: "openai-completions",
                        models: [{ id: "m", name: "M", promptCache: { short: 0 } }],
                    });
                    globalThis.__cacheError = "accepted";
                } catch (e) { globalThis.__cacheError = e.message; }
                pi.registerTool({
                    name: "probe", label: "p", description: "d", parameters: { type: "object" },
                    execute: async () => ({ content: [{ type: "text", text: JSON.stringify(globalThis.__cacheError) }] }),
                });
            };
            "#,
        )
        .await
        .expect("load");
        let providers = host.registered_providers();
        let config = providers.iter().find(|p| p.name == "cached").expect("registered");
        let warm = config.model_prompt_cache("warm").expect("declared");
        assert_eq!(warm.short_secs, Some(300.0));
        assert_eq!(warm.long_secs, Some(3600.0));
        assert!(config.model_prompt_cache("cold").is_none());
        assert!(!providers.iter().any(|p| p.name == "bad-cache"));
        let error = run_json_tool(&host, "probe", "c1").await;
        assert!(error.as_str().unwrap().contains("promptCache"), "{error}");
    });
}

// ---------------------------------------------------------------------------
// project_trust
// ---------------------------------------------------------------------------

#[test]
fn project_trust_first_decision_wins_and_undecided_falls_through() {
    rt().block_on(async {
        let host = host().await;
        host.load(
            entry("trust"),
            r#"
            module.exports = function (pi) {
                globalThis.__ran = [];
                pi.on("project_trust", (event, ctx) => { globalThis.__ran.push("a"); return { trusted: "undecided" }; });
                pi.on("project_trust", (event, ctx) => { globalThis.__ran.push("b:" + event.cwd + ":" + ctx.mode); return { trusted: "yes", remember: true }; });
                pi.on("project_trust", (event, ctx) => { globalThis.__ran.push("c"); return { trusted: "no" }; });
                pi.registerTool({
                    name: "ran", label: "r", description: "d", parameters: { type: "object" },
                    execute: async () => ({ content: [{ type: "text", text: JSON.stringify(globalThis.__ran) }] }),
                });
            };
            "#,
        )
        .await
        .expect("load");
        let outcome = host
            .emit_event_with(
                &ExtensionEvent::ProjectTrust { cwd: "/work".into() },
                Some("print"),
                false,
                "/work",
            )
            .await
            .expect("dispatch");
        let decisions: Vec<&str> = outcome
            .results
            .iter()
            .filter_map(|r| r.get("trusted").and_then(|t| t.as_str()))
            .collect();
        assert_eq!(decisions, ["undecided", "yes"], "the third handler must not run");
        let ran = run_json_tool(&host, "ran", "c1").await;
        assert_eq!(ran, json!(["a", "b:/work:print"]));
    });
}
