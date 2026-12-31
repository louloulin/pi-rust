//! `ctx.modelRegistry` — the facade seven installed packages read.
//!
//! Why this suite exists
//! ---------------------
//!
//! `ctx.modelRegistry` was simply absent from the shim, so every one of those
//! packages died with `TypeError: Cannot read properties of undefined` on its
//! first read. Two of them are hard dependencies rather than conveniences:
//!
//! * `pi-subagents` resolves its watchdog model with
//!   `getAvailable()` / `find()` / `hasConfiguredAuth()` and then *streams*
//!   it with `streamSimple()`;
//! * `pi-web-access` builds its own answer request from
//!   `getApiKeyAndHeaders()`.
//!
//! What these tests pin
//! --------------------
//!
//! 1. **The shape, method by method.** The upstream facade
//!    (`packages/coding-agent/src/core/model-registry.ts`) has 20 members; the
//!    port answers 17 synchronously or through the async import, and the three
//!    that stay in JS (`stream` / `streamSimple` / `complete`) must exist and
//!    be functions.
//! 2. **`find` / `getAvailable` semantics.** `getAvailable()` is *not*
//!    `getAll()`: it filters by configured provider. A host that answered
//!    `getAll()` for both would let `pi-subagents` pick an unauthenticated
//!    model and fail the turn later.
//! 3. **`input` is always present.** The corpus reads
//!    `model.input.includes("text")`; an omitted field is a `TypeError`, so
//!    the host fills `["text"]` when the catalog has no modality.
//! 4. **Async members cross the async import.** `getApiKeyAndHeaders` must
//!    return the `{ok:false, error}` arm rather than rejecting, because every
//!    caller in the corpus branches on `auth.ok`.
//! 5. **The empty view, not a `TypeError`.** A host with no catalog answers
//!    `getAll() === []` and `find() === undefined`.

#![cfg(not(target_arch = "wasm32"))]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use pi_extensions::model_registry::{ModelRegistryHost, ResolvedRequestAuth};
use pi_extensions::{ExtensionEntry, HostOptions, JsExtensionHost};
use serde_json::{json, Value};

static PROBE_COUNTER: AtomicU32 = AtomicU32::new(0);

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

/// A registry with one configured provider and one unconfigured one, so
/// `getAvailable()` filtering is observable.
#[derive(Debug)]
struct TwoProviders {
    calls: std::sync::Mutex<Vec<String>>,
}

impl TwoProviders {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls").clone()
    }
}

#[async_trait]
impl ModelRegistryHost for TwoProviders {
    fn all_models(&self) -> Vec<Value> {
        vec![
            json!({
                "id": "big",
                "name": "Big",
                "api": "anthropic-messages",
                "provider": "acme",
                "baseUrl": "https://api.acme.test",
                "reasoning": true,
                "cost": {"input": 1.0, "output": 2.0, "cacheRead": 0.0, "cacheWrite": 0.0},
                "input": ["text", "image"],
                "contextWindow": 200_000,
                "maxTokens": 8_192,
            }),
            json!({
                "id": "small",
                "name": "Small",
                "api": "openai-responses",
                "provider": "quiet",
                "baseUrl": "https://api.quiet.test",
                "reasoning": false,
                "cost": {"input": 0.0, "output": 0.0, "cacheRead": 0.0, "cacheWrite": 0.0},
                "input": ["text"],
                "contextWindow": 8_000,
                "maxTokens": 1_024,
            }),
        ]
    }

    fn display_name(&self, provider: &str) -> Option<String> {
        (provider == "acme").then(|| "Acme".to_string())
    }

    fn is_configured(&self, provider: &str, registered_api_key: Option<&str>) -> bool {
        provider == "acme" || registered_api_key.is_some()
    }

    fn provider_auth_status(&self, provider: &str, registered_api_key: Option<&str>) -> Value {
        if provider == "acme" {
            json!({"configured": true, "source": "environment", "label": "ACME_API_KEY"})
        } else if registered_api_key.is_some() {
            json!({"configured": true, "source": "runtime"})
        } else {
            json!({"configured": false})
        }
    }

    async fn api_key_and_headers(
        &self,
        provider: &str,
        registered_api_key: Option<&str>,
        _registered_base_url: Option<&str>,
    ) -> Value {
        self.calls
            .lock()
            .expect("calls")
            .push(format!("apiKeyAndHeaders:{provider}"));
        if provider == "acme" {
            serde_json::to_value(ResolvedRequestAuth::resolved(Some("sk-acme".into()))).unwrap()
        } else if registered_api_key.is_some() {
            serde_json::to_value(ResolvedRequestAuth::resolved(
                registered_api_key.map(str::to_string),
            ))
            .unwrap()
        } else {
            serde_json::to_value(ResolvedRequestAuth::failure(provider)).unwrap()
        }
    }

    async fn api_key_for_provider(
        &self,
        provider: &str,
        _registered_api_key: Option<&str>,
    ) -> Option<String> {
        (provider == "acme").then(|| "sk-acme".to_string())
    }

    async fn classify(&self, model: Value, _context: Value, options: Value) -> Option<Value> {
        (model["api"] == "host-classifier").then(|| {
            json!({
                "api": model["api"], "provider": model["provider"], "model": model["id"],
                "answers": {}, "stopReason": "stop", "timestamp": 1,
                "echoedOptions": options,
            })
        })
    }
}

async fn host_with(registry: Option<Arc<dyn ModelRegistryHost>>) -> JsExtensionHost {
    let mut options = HostOptions::default();
    if let Some(registry) = registry {
        options = options.with_model_registry(registry);
    }
    JsExtensionHost::with_options(options).await.expect("host")
}

async fn probe(host: &JsExtensionHost, source: &str) -> Value {
    let unique = PROBE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("pi_ctx_registry/probe-{unique}.mjs"));
    host.load(
        ExtensionEntry {
            source: path,
            id: "ctx_registry".to_string(),
            label: None,
            package_root: None,
        },
        source,
    )
    .await
    .expect("load probe");
    let outcome = host
        .execute_tool("probe", "{}")
        .await
        .expect("execute probe");
    assert!(!outcome.is_error, "probe reported an error: {outcome:?}");
    outcome.details.expect("probe details")
}

/// The probe tool shape every test below uses: `details` is whatever the JS
/// body returned.
fn probe_tool(body: &str) -> String {
    format!(
        r#"
        export default function (pi) {{
            pi.registerTool({{
                name: "probe",
                label: "probe",
                description: "reads ctx.modelRegistry",
                parameters: {{ type: "object" }},
                // Upstream's positional signature: `ctx` is the *fifth*
                // parameter, and a probe written as `(args, ctx)` would bind
                // `ctx` to `params` and assert against the wrong object.
                execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => {{
                    const registry = ctx.modelRegistry;
                    const details = await (async function () {{
                        {body}
                    }})();
                    return {{ content: [{{ type: "text", text: "ok" }}], details: details }};
                }},
            }});
        }}
        "#
    )
}

#[test]
fn ctx_model_registry_exposes_the_upstream_members() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with(Some(TwoProviders::new())).await;
        let details = probe(
            &host,
            &probe_tool(
                r#"
                return {
                    hasRegistry: registry !== undefined && registry !== null,
                    methods: [
                        "refresh", "getError", "getAll", "getAvailable", "find",
                        "hasConfiguredAuth", "getApiKeyAndHeaders", "getProviderAuthStatus",
                        "getProvider", "stream", "streamSimple", "complete",
                        "getProviderDisplayName", "getProviderAuth", "getApiKeyForProvider",
                        "isUsingOAuth", "getRegisteredProviderConfig",
                        "getRegisteredNativeProvider", "getRegisteredProviderIds",
                    ].filter(function (name) { return typeof registry[name] !== "function"; }),
                };
                "#,
            ),
        )
        .await;
        assert_eq!(details["hasRegistry"], true);
        assert_eq!(
            details["methods"],
            json!([]),
            "every upstream member must exist: {details}"
        );
    });
}

#[test]
fn get_all_and_find_use_the_catalogue_while_get_available_filters_it() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with(Some(TwoProviders::new())).await;
        let details = probe(
            &host,
            &probe_tool(
                r#"
                const all = registry.getAll();
                const available = registry.getAvailable();
                const found = registry.find("quiet", "small");
                return {
                    allIds: all.map(function (m) { return m.provider + "/" + m.id; }).sort(),
                    availableIds: available.map(function (m) { return m.provider + "/" + m.id; }),
                    foundId: found && found.id,
                    bigInput: registry.find("acme", "big").input,
                    missing: registry.find("acme", "nope"),
                    input: found && found.input,
                    contextWindow: found && found.contextWindow,
                    maxTokens: found && found.maxTokens,
                };
                "#,
            ),
        )
        .await;
        assert_eq!(details["allIds"], json!(["acme/big", "quiet/small"]));
        // `getAvailable()` is not `getAll()`: only the configured provider.
        assert_eq!(details["availableIds"], json!(["acme/big"]));
        assert_eq!(details["foundId"], "small");
        assert_eq!(details["bigInput"], json!(["text", "image"]));
        assert_eq!(details["missing"], Value::Null);
        // `input` is required upstream and read by the corpus
        // (`model.input.includes("text")`). The shim forwards whatever the
        // implementation reports; filling a missing one is the
        // implementation's job, and `model_registry_bridge.rs` pins that.
        assert_eq!(details["input"], json!(["text"]));
        assert_eq!(details["contextWindow"], 8_000);
        assert_eq!(details["maxTokens"], 1_024);
    });
}

#[test]
fn configured_auth_and_status_split_env_from_stored_credentials() {
    let runtime = rt();
    runtime.block_on(async {
        let registry = TwoProviders::new();
        let host = host_with(Some(registry.clone())).await;
        let details = probe(
            &host,
            &probe_tool(
                r#"
                const big = registry.find("acme", "big");
                const quiet = registry.find("quiet", "small");
                return {
                    bigAuth: registry.hasConfiguredAuth(big),
                    quietAuth: registry.hasConfiguredAuth(quiet),
                    bigStatus: registry.getProviderAuthStatus("acme"),
                    quietStatus: registry.getProviderAuthStatus("quiet"),
                    displayName: await registry.getProviderDisplayName("acme"),
                    fallbackName: await registry.getProviderDisplayName("quiet"),
                };
                "#,
            ),
        )
        .await;
        assert_eq!(details["bigAuth"], true);
        assert_eq!(details["quietAuth"], false);
        assert_eq!(details["bigStatus"]["configured"], true);
        assert_eq!(details["bigStatus"]["label"], "ACME_API_KEY");
        assert_eq!(details["quietStatus"]["configured"], false);
        assert_eq!(details["displayName"], "Acme");
        // Upstream's own fallback is `?? provider`, which the shim keeps.
        assert_eq!(details["fallbackName"], "quiet");
    });
}

#[test]
fn api_key_and_headers_answers_both_arms_instead_of_rejecting() {
    let runtime = rt();
    runtime.block_on(async {
        let registry = TwoProviders::new();
        let host = host_with(Some(registry.clone())).await;
        let details = probe(
            &host,
            &probe_tool(
                r#"
                const big = registry.find("acme", "big");
                const quiet = registry.find("quiet", "small");
                const ok = await registry.getApiKeyAndHeaders(big);
                let failure;
                try {
                    failure = await registry.getApiKeyAndHeaders(quiet);
                } catch (error) {
                    failure = { threw: String(error && error.message ? error.message : error) };
                }
                return { ok: ok, failure: failure, keyFor: await registry.getApiKeyForProvider("acme") };
                "#,
            ),
        )
        .await;
        assert_eq!(details["ok"]["ok"], true);
        assert_eq!(details["ok"]["apiKey"], "sk-acme");
        // Every caller in the corpus branches on `auth.ok`; a rejection here
        // would escape as an unhandled promise instead.
        assert_eq!(details["failure"]["ok"], false);
        assert!(details["failure"]["error"].is_string(), "{details}");
        assert!(details["failure"].get("threw").is_none(), "{details}");
        assert_eq!(details["keyFor"], "sk-acme");
        let calls = registry.calls();
        assert!(
            calls.contains(&"apiKeyAndHeaders:acme".to_string()),
            "the async import must carry the call: {calls:?}"
        );
    });
}

#[test]
fn a_host_with_no_registry_answers_the_empty_view() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with(None).await;
        let details = probe(
            &host,
            &probe_tool(
                r#"
                const auth = await registry.getApiKeyAndHeaders({ provider: "acme", id: "big" });
                return {
                    all: registry.getAll(),
                    available: registry.getAvailable(),
                    found: registry.find("acme", "big"),
                    auth: auth,
                    ids: registry.getRegisteredProviderIds(),
                    refresh: await registry.refresh(),
                };
                "#,
            ),
        )
        .await;
        assert_eq!(details["all"], json!([]));
        assert_eq!(details["available"], json!([]));
        assert_eq!(details["found"], Value::Null);
        assert_eq!(details["auth"]["ok"], false);
        assert_eq!(details["ids"], json!([]));
        assert_eq!(details["refresh"]["aborted"], false);
    });
}

/// `pi.registerProvider(name, { models })` is the documented way to add a
/// gateway's catalogue, and upstream's `getAll()` shows those rows next to
/// the built-ins — `pi-background-tasks` builds its whole context-window
/// index from `getAll()`, so a provider this build's generated table has
/// never heard of still has to appear. The merge happens on the host side
/// (the registration lives in the host's own state), which is what these
/// assertions pin.
#[test]
fn a_registered_providers_models_join_the_catalogue() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with(None).await;
        let details = probe(
            &host,
            r#"
            export default function (pi) {
                pi.registerProvider("gateway", {
                    displayName: "Gateway",
                    baseUrl: "https://gateway.test",
                    apiKey: "$GATEWAY_KEY",
                    api: "openai-completions",
                    models: [
                        { id: "gw-small", name: "GW Small", contextWindow: 32_000, maxTokens: 2_048 },
                    ],
                });
                pi.registerTool({
                    name: "probe",
                    label: "probe",
                    description: "reads the merged registry",
                    parameters: { type: "object", properties: {} },
                    execute: async (_toolCallId, _params, _signal, _onUpdate, ctx) => {
                        const registry = ctx.modelRegistry;
                        const details = await (async function () {
                            const row = registry.find("gateway", "gw-small");
                            const auth = await registry.getApiKeyAndHeaders(row);
                            return {
                                row: row,
                                ids: registry.getRegisteredProviderIds(),
                                config: registry.getRegisteredProviderConfig("gateway"),
                                native: registry.getRegisteredNativeProvider("gateway"),
                                status: registry.getProviderAuthStatus("gateway"),
                                auth: auth,
                            };
                        })();
                        return { content: [{ type: "text", text: "ok" }], details: details };
                    },
                });
            }
            "#,
        )
        .await;
        // The row is stamped with the registration's provider and api, and
        // carries an `input` array the corpus can read.
        assert_eq!(details["row"]["provider"], "gateway");
        assert_eq!(details["row"]["api"], "openai-completions");
        assert_eq!(details["row"]["input"], json!(["text"]));
        assert_eq!(details["row"]["contextWindow"], 32_000);
        assert_eq!(details["ids"], json!(["gateway"]));
        assert_eq!(details["config"]["baseUrl"], "https://gateway.test");
        // A registration that came through `(name, config)` is not a native
        // provider object, so the native accessor stays absent.
        assert_eq!(details["native"], Value::Null);
        // `source: "runtime"` is upstream's label for a runtime-registered
        // credential; the key itself is a `$VAR` reference this host cannot
        // resolve without the variable set, so `configured` follows that.
        assert!(details["status"]["configured"].is_boolean(), "{details}");
        assert_eq!(details["auth"]["ok"], false);
        assert!(
            details["auth"]["error"].as_str().unwrap_or_default().contains("gateway"),
            "the failure must name the provider: {details}"
        );
    });
}

#[test]
fn stream_simple_stays_in_js_and_reports_an_unregistered_api() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with(Some(TwoProviders::new())).await;
        let details = probe(
            &host,
            &probe_tool(
                r#"
                let streamed;
                try {
                    registry.streamSimple(
                        { provider: "acme", id: "big", api: "not-a-real-api" },
                        { messages: [] },
                        {},
                    );
                    streamed = "no error";
                } catch (error) {
                    streamed = error && error.message ? error.message : String(error);
                }
                return { streamed: streamed };
                "#,
            ),
        )
        .await;
        // The shim resolves the api provider itself, so an api with no
        // registration fails with upstream's own message rather than a
        // host-level gap error.
        assert!(
            details["streamed"]
                .as_str()
                .unwrap_or_default()
                .contains("No API provider registered"),
            "{details}"
        );
    });
}

#[test]
fn classify_and_generate_images_go_through_the_host_port() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with(Some(TwoProviders::new())).await;
        let details = probe(
            &host,
            &probe_tool(
                r#"
                const served = await registry.classify(
                    { id: "m", api: "host-classifier", provider: "acme" },
                    { state: {}, questions: {} },
                    { apiKey: "k", temperature: 0.5, signal: new AbortController().signal },
                );
                const declined = await registry.classify(
                    { id: "m", api: "nobody", provider: "acme" }, { state: {}, questions: {} });
                const images = await registry.generateImages(
                    { id: "m", api: "nobody", provider: "acme" }, { input: [] });
                return { served, declined, images };
                "#,
            ),
        )
        .await;
        assert_eq!(details["served"]["stopReason"], "stop");
        // Only serializable options cross; the signal does not.
        assert_eq!(
            details["served"]["echoedOptions"],
            json!({"apiKey": "k", "temperature": 0.5})
        );
        assert_eq!(details["declined"]["stopReason"], "error");
        assert!(details["declined"]["errorMessage"]
            .as_str()
            .unwrap()
            .contains("nobody"));
        assert_eq!(details["images"]["stopReason"], "error");
    });
}

#[test]
fn session_projection_and_theme_style_exist_on_the_ctx() {
    let runtime = rt();
    runtime.block_on(async {
        let host = host_with(Some(TwoProviders::new())).await;
        let details = probe(
            &host,
            &probe_tool(
                r#"
                const projection = ctx.sessionManager.buildSessionProjection();
                return {
                    projection,
                    styled: ctx.ui.theme.style("x", { bold: true }),
                    styleIsFunction: typeof ctx.ui.theme.style === "function",
                };
                "#,
            ),
        )
        .await;
        assert_eq!(
            details["projection"],
            json!({"entries": [], "messages": [], "thinkingLevel": "off", "model": null})
        );
        assert_eq!(details["styleIsFunction"], true);
        // A plain palette (no host theme published) leaves the text unstyled.
        assert_eq!(details["styled"], "x");
    });
}
