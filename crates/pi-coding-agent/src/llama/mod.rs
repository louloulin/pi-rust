//! Built-in llama.cpp provider (upstream `extensions/llama/`).
//!
//! Dormant until a server is configured, like upstream: either
//! `LLAMA_BASE_URL` is set, or `auth.json` holds a `llama.cpp` credential
//! with `env.LLAMA_BASE_URL` (what `/login llama.cpp` stores). On startup the
//! server is asked for its router catalog and the selectable chat models are
//! registered as the `llama.cpp` provider (OpenAI-compatible, `<server>/v1`).
//! A server that is down or not in router mode just leaves the provider out.
//!
//! * [`client`] — router management API (list / load / unload / download,
//!   SSE progress).
//! * [`provider`] — selectability rules and model construction.
//! * [`huggingface`] — GGUF search for downloads.
//!
//! * [`ui`] — the `/llama` screens built from `pi_tui` components.
//! * [`manager`] — the `/llama` command flow over those screens.
//!
//! Classifier models and the `/login` prompt flow live in [`provider`].
//! Classifier rows are published to `pi_ai::classifier`'s runtime registry
//! ([`publish_classifiers`]) at startup and on every `/llama` catalog sync.
//! The interactive `/llama` command mounts [`ui::LlamaViewHandle`] and drains
//! a [`manager::LlamaSession`] (see `interactive/llama_command.rs`).

use std::collections::HashMap;
use std::time::Duration;

use pi_extensions::{RegisteredProviderConfig, RegisteredProviders};
use serde_json::Value;

/// The slash command name upstream registers.
pub const COMMAND_NAME: &str = "llama";
/// Its description.
pub const COMMAND_DESCRIPTION: &str = "Manage llama.cpp router models";

pub mod client;
pub mod huggingface;
pub mod manager;
pub mod provider;
pub mod ui;

use client::{llama_inference_url, normalize_llama_server_url, LlamaClient};
use provider::{
    catalog_models, chat_models_of, classifier_models, router_autoload_enabled, LLAMA_PROVIDER_ID,
};

/// How long startup waits for the server before leaving the provider out.
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(3);

/// A configured server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlamaServer {
    /// Normalized management URL.
    pub url: String,
    /// API key, when one is configured.
    pub api_key: Option<String>,
}

/// The configured server, if any. A stored credential's
/// `env.LLAMA_BASE_URL` wins over the environment variable; the key is the
/// credential's `key`, else `LLAMA_API_KEY`.
pub fn resolve_server(
    env: &dyn Fn(&str) -> Option<String>,
    auth_json: Option<&Value>,
) -> Result<Option<LlamaServer>, String> {
    let credential = auth_json
        .and_then(|a| a.get(LLAMA_PROVIDER_ID))
        .filter(|c| c.get("type").and_then(Value::as_str) == Some("api_key"));
    let configured = credential
        .and_then(|c| c.get("env"))
        .and_then(|e| e.get("LLAMA_BASE_URL"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_string)
        .or_else(|| {
            env("LLAMA_BASE_URL")
                .map(|u| u.trim().to_string())
                .filter(|u| !u.is_empty())
        });
    let Some(configured) = configured else {
        return Ok(None);
    };
    let api_key = credential
        .and_then(|c| c.get("key"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|k| !k.is_empty())
        .or_else(|| env("LLAMA_API_KEY").filter(|k| !k.is_empty()));
    Ok(Some(LlamaServer {
        url: normalize_llama_server_url(&configured)?,
        api_key,
    }))
}

/// The declarative provider registration for discovered `models`.
pub fn provider_config(server: &LlamaServer, models: Vec<Value>) -> RegisteredProviderConfig {
    RegisteredProviderConfig {
        name: LLAMA_PROVIDER_ID.to_string(),
        display_name: Some("llama.cpp".to_string()),
        base_url: llama_inference_url(&server.url).ok(),
        api_key: Some(
            server
                .api_key
                .clone()
                .unwrap_or_else(|| "local".to_string()),
        ),
        api: Some("openai-completions".to_string()),
        models: Value::Array(models),
        ..RegisteredProviderConfig::default()
    }
}

/// Discover the configured server's models and append the `llama.cpp`
/// provider to `providers`. Does nothing when `disabled` (`--no-extensions`),
/// offline, unconfigured, unreachable, or when something already registered
/// a `llama.cpp` provider.
pub fn register(
    runtime: &tokio::runtime::Runtime,
    providers: &mut RegisteredProviders,
    disabled: bool,
) {
    if disabled || providers.iter().any(|p| p.name == LLAMA_PROVIDER_ID) {
        return;
    }
    let env = |name: &str| std::env::var(name).ok();
    if matches!(env("PI_OFFLINE").as_deref(), Some("1" | "true" | "yes")) {
        return;
    }
    let server = match configured_server() {
        Ok(Some(server)) => server,
        Ok(None) => return,
        Err(error) => {
            crate::startup_log::log_message(&format!("pi: llama.cpp server URL ignored: {error}"));
            return;
        }
    };
    let models = match runtime.block_on(discover(&server)) {
        Ok(models) if !models.is_empty() => models,
        Ok(_) => return,
        Err(error) => {
            crate::startup_log::log_message(&format!(
                "pi: llama.cpp models unavailable at {}: {error}",
                server.url
            ));
            return;
        }
    };
    let mut configs = providers.configs().to_vec();
    configs.push(provider_config(&server, models));
    *providers = match providers.host().cloned() {
        Some(host) => RegisteredProviders::with_host(configs, host),
        None => RegisteredProviders::declarations_only(configs),
    };
}

/// The configured server from the environment and `auth.json`.
pub fn configured_server() -> Result<Option<LlamaServer>, String> {
    let env = |name: &str| std::env::var(name).ok();
    let auth: Option<Value> = std::fs::read_to_string(crate::paths::auth_json_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok());
    resolve_server(&env, auth.as_ref())
}

/// Whether `/llama` is available: a valid server is configured.
pub fn is_configured() -> bool {
    matches!(configured_server(), Ok(Some(_)))
}

/// Publish the classifier rows of `catalog` to the runtime classifier
/// registry (what upstream's `getAllModels()` adds next to the chat models).
/// Returns how many were published.
pub fn publish_classifiers(
    catalog: &[client::LlamaModelInfo],
    server_url: &str,
    router_autoload: bool,
) -> Result<usize, String> {
    let rows = classifier_models(catalog, server_url, router_autoload)?;
    let mut models = Vec::with_capacity(rows.len());
    for row in rows {
        models.push(
            serde_json::from_value::<pi_ai::classifier::ClassifierModel>(row)
                .map_err(|e| format!("classifier model: {e}"))?,
        );
    }
    let count = models.len();
    pi_ai::classifier::set_provider_classifier_models(LLAMA_PROVIDER_ID, models);
    Ok(count)
}

/// Replace the `llama.cpp` chat models in the live router and catalog with
/// the selectable entries of `catalog` (upstream `setCatalog` followed by
/// `modelRegistry.refresh`). A catalog with no chat models empties the
/// provider's list.
pub fn apply_catalog(
    router: &mut crate::provider::ProviderRouter,
    models: &mut pi_ai::Models,
    server: &LlamaServer,
    catalog: &[client::LlamaModelInfo],
    router_autoload: bool,
) -> Result<(), String> {
    let rows = catalog_models(catalog, &server.url, router_autoload)?;
    if rows.is_empty() {
        models.set_provider(pi_protocol::ProviderId::new(LLAMA_PROVIDER_ID), Vec::new());
    }
    let configs = [provider_config(server, rows)];
    crate::extensions::wiring::apply_registered_providers_with_env(
        router,
        models,
        &configs,
        &|name| std::env::var(name).ok(),
    );
    Ok(())
}

async fn discover(server: &LlamaServer) -> Result<Vec<Value>, String> {
    let client = LlamaClient::new(&server.url, server.api_key.clone())?;
    tokio::time::timeout(DISCOVERY_TIMEOUT, async {
        let catalog = client.list(false).await?;
        let autoload = router_autoload_enabled(&client, &catalog).await;
        // Classifier rows ride along with the chat catalog, as upstream's
        // single `refreshModels` returns both.
        publish_classifiers(&catalog, &server.url, autoload)?;
        chat_models_of(&client, &catalog, autoload, &HashMap::new()).await
    })
    .await
    .map_err(|_| "timed out".to_string())?
}

#[cfg(test)]
mod tests {
    use super::client::*;
    use super::provider::discover_models;
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_util::sync::CancellationToken;

    /// `(method, path-and-query, body)` -> `(status, json body)`.
    type Handler = Arc<dyn Fn(&str, &str, &str) -> (u16, String) + Send + Sync>;

    /// A one-shot-per-connection HTTP/1.1 mock server on 127.0.0.1.
    async fn serve(handler: Handler) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut data = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let (head, body) = loop {
                        let n = socket.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        data.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&data).to_string();
                        if let Some(end) = text.find("\r\n\r\n") {
                            let head = text[..end].to_string();
                            let length = head
                                .lines()
                                .find_map(|l| {
                                    l.to_lowercase()
                                        .strip_prefix("content-length:")
                                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                                })
                                .unwrap_or(0);
                            if text.len() >= end + 4 + length {
                                break (head, text[end + 4..end + 4 + length].to_string());
                            }
                        }
                    };
                    let mut request_line = head.lines().next().unwrap_or("").split(' ');
                    let method = request_line.next().unwrap_or("").to_string();
                    let path = request_line.next().unwrap_or("").to_string();
                    let (status, payload) = handler(&method, &path, &body);
                    let response = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        url
    }

    fn catalog_json() -> String {
        serde_json::json!({ "data": [
            { "id": "loaded", "status": { "value": "loaded" },
              "meta": { "n_ctx": 32768 } },
            { "id": "asleep", "status": { "value": "sleeping" } },
            { "id": "preset", "source": "preset", "status": { "value": "unloaded" } },
            { "id": "cold", "status": { "value": "unloaded" } },
        ]})
        .to_string()
    }

    #[test]
    fn urls_are_normalized() {
        assert_eq!(
            normalize_llama_server_url("http://127.0.0.1:8080/v1/").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            normalize_llama_server_url("https://example.com/prefix/v1").unwrap(),
            "https://example.com/prefix"
        );
        assert_eq!(
            normalize_llama_server_url(" http://h:1/?a=1#x ").unwrap(),
            "http://h:1"
        );
        assert!(normalize_llama_server_url("file:///tmp/llama")
            .unwrap_err()
            .contains("http or https"));
        assert_eq!(llama_inference_url("http://h:1/").unwrap(), "http://h:1/v1");
    }

    #[test]
    fn dormant_until_configured_and_credential_wins() {
        let none = |_: &str| None;
        assert_eq!(resolve_server(&none, None).unwrap(), None);
        let env = |name: &str| match name {
            "LLAMA_BASE_URL" => Some("http://env:1/v1".to_string()),
            "LLAMA_API_KEY" => Some("envkey".to_string()),
            _ => None,
        };
        let server = resolve_server(&env, None).unwrap().unwrap();
        assert_eq!(
            server,
            LlamaServer {
                url: "http://env:1".into(),
                api_key: Some("envkey".into())
            }
        );
        let auth = serde_json::json!({ "llama.cpp": { "type": "api_key", "key": "k", "env": { "LLAMA_BASE_URL": "http://cred:2" } } });
        let server = resolve_server(&env, Some(&auth)).unwrap().unwrap();
        assert_eq!(
            server,
            LlamaServer {
                url: "http://cred:2".into(),
                api_key: Some("k".into())
            }
        );
        let bad = |name: &str| (name == "LLAMA_BASE_URL").then(|| "ftp://x".to_string());
        assert!(resolve_server(&bad, None).is_err());
    }

    #[tokio::test]
    async fn discovers_selectable_models_and_reads_chat_templates() {
        let props_calls = Arc::new(AtomicUsize::new(0));
        let calls = props_calls.clone();
        let url = serve(Arc::new(move |_, path, _| {
            if path.starts_with("/models") {
                (200, catalog_json())
            } else if path.starts_with("/props?model=loaded") {
                calls.fetch_add(1, Ordering::SeqCst);
                assert!(path.contains("autoload=false"), "{path}");
                (
                    200,
                    r#"{"chat_template":"x enable_thinking y"}"#.to_string(),
                )
            } else if path == "/props" {
                (200, r#"{"models_autoload":true}"#.to_string())
            } else {
                (404, "{}".to_string())
            }
        }))
        .await;
        let client = LlamaClient::new(&format!("{url}/v1"), Some("secret".into())).unwrap();
        let models = discover_models(&client, &HashMap::new()).await.unwrap();
        let ids: Vec<_> = models
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect();
        // `cold` is unloaded without a preset source, so it is not routable.
        assert_eq!(ids, ["loaded", "asleep", "preset"]);
        assert_eq!(models[0]["reasoning"], true);
        assert_eq!(models[0]["contextWindow"], 32768);
        assert_eq!(models[1]["reasoning"], false);
        assert_eq!(
            props_calls.load(Ordering::SeqCst),
            1,
            "only loaded models are probed"
        );
        assert_eq!(models[0]["baseUrl"], format!("{url}/v1"));

        let config = provider_config(
            &LlamaServer {
                url: url.clone(),
                api_key: None,
            },
            models,
        );
        assert_eq!(config.name, "llama.cpp");
        assert_eq!(config.api.as_deref(), Some("openai-completions"));
        assert_eq!(config.api_key.as_deref(), Some("local"));
    }

    #[tokio::test]
    async fn presets_are_hidden_without_router_autoload() {
        let url = serve(Arc::new(|_, path, _| {
            if path == "/models" {
                (200, catalog_json())
            } else if path == "/props" {
                (200, r#"{"models_autoload":false}"#.to_string())
            } else {
                (200, "{}".to_string())
            }
        }))
        .await;
        let client = LlamaClient::new(&url, None).unwrap();
        let ids: Vec<_> = discover_models(&client, &HashMap::new())
            .await
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, ["loaded", "asleep"]);
    }

    #[tokio::test]
    async fn errors_carry_the_server_message_and_router_mode_is_checked() {
        let url = serve(Arc::new(|_, path, _| match path {
            "/models" => (401, r#"{"error":{"message":"bad key"}}"#.to_string()),
            "/props" => (500, "oops".to_string()),
            _ => (200, r#"{"data":[{"id":"x"}]}"#.to_string()),
        }))
        .await;
        let client = LlamaClient::new(&url, None).unwrap();
        assert_eq!(client.list(false).await.unwrap_err(), "bad key");
        assert_eq!(
            client.props(None).await.unwrap_err(),
            "llama.cpp returned HTTP 500"
        );

        let url = serve(Arc::new(|_, _, _| {
            (200, r#"{"data":[{"id":"x"}]}"#.to_string())
        }))
        .await;
        let client = LlamaClient::new(&url, None).unwrap();
        assert_eq!(
            client.list(false).await.unwrap_err(),
            "Server is not running in llama.cpp router mode"
        );
        let url = serve(Arc::new(|_, _, _| (200, "{}".to_string()))).await;
        let client = LlamaClient::new(&url, None).unwrap();
        assert_eq!(
            client.list(false).await.unwrap_err(),
            "llama.cpp returned an invalid model catalog"
        );
    }

    #[tokio::test]
    async fn unreachable_server_is_a_connection_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let client = LlamaClient::new(&url, None).unwrap();
        assert_eq!(
            client.list(false).await.unwrap_err(),
            "Could not connect to the server."
        );
    }

    #[tokio::test]
    async fn load_waits_until_the_catalog_reports_loaded() {
        let lists = Arc::new(AtomicUsize::new(0));
        let loads = Arc::new(AtomicUsize::new(0));
        let (l, ld) = (lists.clone(), loads.clone());
        let url = serve(Arc::new(move |method, path, body| match (method, path) {
            ("POST", "/models/load") => {
                assert_eq!(body, r#"{"model":"m"}"#);
                ld.fetch_add(1, Ordering::SeqCst);
                (200, "{}".to_string())
            }
            ("GET", "/models") => {
                let n = l.fetch_add(1, Ordering::SeqCst);
                let status = if n == 0 { "loading" } else { "loaded" };
                (
                    200,
                    format!(r#"{{"data":[{{"id":"m","status":{{"value":"{status}"}}}}]}}"#),
                )
            }
            _ => (404, "{}".to_string()),
        }))
        .await;
        let client = LlamaClient::new(&url, None).unwrap();
        let entry = client
            .load_and_wait("m", Arc::new(|_| {}), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(entry.status.value, "loaded");
        assert_eq!(loads.load(Ordering::SeqCst), 1);
        assert!(lists.load(Ordering::SeqCst) >= 2);
    }

    #[tokio::test]
    async fn a_failed_load_reports_the_exit_code() {
        let url = serve(Arc::new(|method, path, _| match (method, path) {
            ("GET", "/models") => (
                200,
                r#"{"data":[{"id":"m","status":{"value":"unloaded","failed":true,"exit_code":3}}]}"#.to_string(),
            ),
            _ => (200, "{}".to_string()),
        }))
        .await;
        let client = LlamaClient::new(&url, None).unwrap();
        let error = client
            .load_and_wait("m", Arc::new(|_| {}), &CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(error, "Model exited with code 3");
    }

    #[tokio::test]
    async fn unload_waits_for_unloaded() {
        let lists = Arc::new(AtomicUsize::new(0));
        let l = lists.clone();
        let url = serve(Arc::new(move |method, path, _| match (method, path) {
            ("POST", "/models/unload") => (200, "{}".to_string()),
            ("GET", "/models") => {
                let status = if l.fetch_add(1, Ordering::SeqCst) == 0 {
                    "loaded"
                } else {
                    "unloaded"
                };
                (
                    200,
                    format!(r#"{{"data":[{{"id":"m","status":{{"value":"{status}"}}}}]}}"#),
                )
            }
            _ => (404, "{}".to_string()),
        }))
        .await;
        let client = LlamaClient::new(&url, None).unwrap();
        client
            .unload_and_wait("m", &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(lists.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn download_returns_the_reloaded_catalog() {
        let url = serve(Arc::new(|method, path, body| match (method, path) {
            ("POST", "/models") => {
                assert_eq!(body, r#"{"model":"org/m:Q4_K_M"}"#);
                (200, "{}".to_string())
            }
            ("GET", "/models") => (
                200,
                r#"{"data":[{"id":"org/m:Q4_K_M","status":{"value":"unloaded"}}]}"#.to_string(),
            ),
            ("GET", "/models?reload=1") => (
                200,
                r#"{"data":[{"id":"org/m:Q4_K_M","status":{"value":"unloaded"}},{"id":"other","status":{"value":"unloaded"}}]}"#.to_string(),
            ),
            _ => (404, "{}".to_string()),
        }))
        .await;
        let client = LlamaClient::new(&url, None).unwrap();
        let catalog = client
            .download_and_wait("org/m:Q4_K_M", Arc::new(|_| {}), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(catalog.len(), 2);
    }

    #[tokio::test]
    async fn hugging_face_search_and_details_use_the_api() {
        let url = serve(Arc::new(|_, path, _| {
            if path.starts_with("/api/models?") {
                assert!(path.contains("filter=gguf") && path.contains("search=qwen"), "{path}");
                (200, r#"[{"id":"org/a","downloads":5},{"id":"org/b"},{"nope":1}]"#.to_string())
            } else if path == "/api/models/org/a?blobs=true" {
                (200, r#"{"id":"org/a","gated":"auto","siblings":[{"rfilename":"a-Q4_K_M.gguf","size":10}]}"#.to_string())
            } else {
                (404, r#"{"error":"missing"}"#.to_string())
            }
        }))
        .await;
        let hf = huggingface::HuggingFaceClient::new(None, Some(&url));
        let found = hf.search("qwen").await.unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[1].downloads, 0);
        let details = hf.details("org/a").await.unwrap();
        assert_eq!(details.gated, huggingface::Gated::Auto);
        assert_eq!(details.quantizations[0].size, Some(10));
        assert_eq!(hf.details("org/zzz").await.unwrap_err(), "missing");
    }

    #[test]
    fn sse_frames_are_split_and_joined() {
        let mut buffer =
            "data: {\"a\":1}\r\n\r\nevent: x\ndata: p1\ndata: p2\n\ndata: part".to_string();
        let frames = drain_sse_frames(&mut buffer);
        assert_eq!(frames, ["{\"a\":1}", "p1\np2"]);
        assert_eq!(buffer, "data: part");
    }

    #[test]
    fn progress_parsers() {
        let load =
            serde_json::json!({"progress": {"stages": ["a_b", "c"], "current": "c", "value": 0.5}});
        let p = parse_load_progress(&load).unwrap();
        assert_eq!(p.message, "Loading c");
        assert_eq!(p.ratio, Some(0.75));
        let p = parse_load_progress(&serde_json::json!({"progress": {"stage": "a_b"}})).unwrap();
        assert_eq!(p.message, "Loading a b");
        let dl = serde_json::json!({"progress": {"f1": {"done": 512, "total": 1024}, "f2": {"done": 512, "total": 1024}}});
        let p = parse_download_progress(&dl).unwrap();
        assert_eq!(p.ratio, Some(0.5));
        assert_eq!(p.detail.as_deref(), Some("1.00 KiB / 2.00 KiB"));
        assert!(parse_download_progress(&serde_json::json!({})).is_none());
        assert_eq!(format_bytes(12), "12 B");
        assert_eq!(format_bytes(15 * 1024 * 1024), "15.0 MiB");
    }

    struct Scripted {
        answers: std::sync::Mutex<Vec<String>>,
        prompts: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl pi_ai::auth::AuthInteraction for Scripted {
        fn signal(&self) -> Option<&pi_ai::AbortSignal> {
            None
        }
        async fn prompt(
            &self,
            prompt: pi_ai::auth::AuthPrompt,
        ) -> Result<String, pi_ai::auth::AuthError> {
            let kind = match prompt {
                pi_ai::auth::AuthPrompt::Text { message, .. } => format!("text:{message}"),
                pi_ai::auth::AuthPrompt::Secret { message, .. } => format!("secret:{message}"),
                _ => "other".to_string(),
            };
            self.prompts.lock().unwrap().push(kind);
            Ok(self.answers.lock().unwrap().remove(0))
        }
        fn notify(&self, _event: pi_ai::auth::AuthEvent) {}
    }

    #[tokio::test]
    async fn login_prompts_verifies_the_server_and_stores_the_url() {
        let handler: Handler = Arc::new(|_, path, _| {
            assert!(path.starts_with("/models"));
            (200, catalog_json())
        });
        let url = serve(handler).await;
        let interaction = Scripted {
            answers: std::sync::Mutex::new(vec![format!("{url}/v1"), "  secret ".to_string()]),
            prompts: Default::default(),
        };
        let credential = provider::login(&interaction, None).await.unwrap();
        assert_eq!(credential.key.as_deref(), Some("secret"));
        assert_eq!(
            credential
                .env
                .unwrap()
                .get("LLAMA_BASE_URL")
                .map(String::as_str),
            Some(url.as_str())
        );
        assert_eq!(
            *interaction.prompts.lock().unwrap(),
            ["text:llama.cpp server URL", "secret:API key (optional)"]
        );
    }

    #[tokio::test]
    async fn login_rejects_an_unreachable_server_and_a_bad_scheme() {
        let interaction = Scripted {
            answers: std::sync::Mutex::new(vec!["ftp://x".to_string(), String::new()]),
            prompts: Default::default(),
        };
        assert!(provider::login(&interaction, None).await.is_err());
        let handler: Handler = Arc::new(|_, _, _| (500, "{}".to_string()));
        let url = serve(handler).await;
        let interaction = Scripted {
            answers: std::sync::Mutex::new(vec![url, String::new()]),
            prompts: Default::default(),
        };
        assert!(provider::login(&interaction, None).await.is_err());
    }

    #[test]
    fn classifier_rows_cover_decision_and_chat_models_and_deserialize() {
        let mut decision = client::LlamaModelInfo {
            id: "dec".into(),
            status: client::LlamaStatus {
                value: "loaded".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        decision.architecture = Some(client::LlamaArchitecture {
            input_modalities: vec![],
            output_modalities: vec!["decisions".into()],
        });
        let chat = client::LlamaModelInfo {
            id: "chat".into(),
            status: client::LlamaStatus {
                value: "sleeping".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let cold = client::LlamaModelInfo {
            id: "cold".into(),
            ..Default::default()
        };
        let rows =
            provider::classifier_models(&[decision, chat, cold], "http://h:1", false).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["api"], "typesafe-system-one");
        assert_eq!(rows[0]["baseUrl"], "http://h:1/v1");
        assert_eq!(rows[1]["api"], "llama-cpp-classify");
        assert_eq!(rows[1]["baseUrl"], "http://h:1");
        for row in rows {
            let parsed: pi_ai::classifier::ClassifierModel = serde_json::from_value(row).unwrap();
            assert_eq!(parsed.provider.0, "llama.cpp");
        }
    }

    // -- /llama session flow over the mock server --------------------------

    use super::manager::{LlamaSession, NotifyLevel, SessionEvent};
    use pi_tui::input::KeyCode;
    use pi_tui::{styled::plain_text, Component, Key, KeyModifiers};

    async fn wait_for_screen(view: &ui::LlamaViewHandle, needle: &str) {
        for _ in 0..200 {
            let shown: String = view
                .render(80)
                .iter()
                .map(|l| plain_text(l))
                .collect::<Vec<_>>()
                .join("\n");
            if shown.contains(needle) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("screen never showed {needle:?}");
    }

    async fn next_event(
        session: &mut LlamaSession,
        queue: &mut std::collections::VecDeque<SessionEvent>,
    ) -> SessionEvent {
        for _ in 0..200 {
            queue.extend(session.drain());
            if let Some(event) = queue.pop_front() {
                return event;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("no session event");
    }

    #[tokio::test]
    async fn session_unloads_a_model_and_publishes_catalog_and_classifiers() {
        let unloaded = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = unloaded.clone();
        let url = serve(Arc::new(move |method, path, body| match (method, path) {
            ("POST", "/models/unload") => {
                assert_eq!(body, r#"{"model":"m"}"#);
                flag.store(true, Ordering::SeqCst);
                (200, "{}".to_string())
            }
            ("GET", p) if p.starts_with("/models") => {
                let status = if flag.load(Ordering::SeqCst) {
                    "unloaded"
                } else {
                    "loaded"
                };
                (
                    200,
                    format!(r#"{{"data":[{{"id":"m","status":{{"value":"{status}"}}}}]}}"#),
                )
            }
            _ => (404, "{}".to_string()),
        }))
        .await;
        let server = LlamaServer {
            url: url.clone(),
            api_key: None,
        };
        let (mut view, mut session) = LlamaSession::start(server).unwrap();
        let mut queue = std::collections::VecDeque::new();

        // Opening the manager reads the catalog: classifiers are published
        // and the loop is told about the chat models.
        match next_event(&mut session, &mut queue).await {
            SessionEvent::Catalog {
                catalog,
                router_autoload,
            } => {
                assert_eq!(catalog.len(), 1);
                assert!(!router_autoload);
            }
            other => panic!("unexpected {other:?}"),
        }
        let published = pi_ai::classifier::provider_classifier_models(LLAMA_PROVIDER_ID);
        assert_eq!(published.len(), 1);
        assert_eq!(published[0].id, "m");
        assert_eq!(
            published[0].base_url, url,
            "chat models use the llama-cpp-classify fallback"
        );
        assert!(pi_ai::classifier::find_classifier_model(LLAMA_PROVIDER_ID, "m").is_some());

        // Enter on the loaded model -> "Unload model?" -> Yes.
        wait_for_screen(&view, "llama.cpp models").await;
        view.handle_input(Key::new(KeyCode::Enter, KeyModifiers::NONE));
        wait_for_screen(&view, "Unload model?").await;
        view.handle_input(Key::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            next_event(&mut session, &mut queue).await,
            SessionEvent::Catalog { .. }
        ));
        assert_eq!(
            next_event(&mut session, &mut queue).await,
            SessionEvent::Notify("Unloaded m".to_string(), NotifyLevel::Info)
        );
        assert!(unloaded.load(Ordering::SeqCst));
        // The refreshed catalog shows the model as unloaded, so no chat model is selectable.
        let after = pi_ai::classifier::provider_classifier_models(LLAMA_PROVIDER_ID);
        assert!(after.is_empty());

        // Esc on the list ends the session.
        wait_for_screen(&view, "llama.cpp models").await;
        view.handle_input(Key::new(KeyCode::Esc, KeyModifiers::NONE));
        for _ in 0..200 {
            if session.is_finished() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("session did not finish");
    }

    #[tokio::test]
    async fn session_offers_retry_when_the_server_is_down() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let (mut view, session) = LlamaSession::start(LlamaServer { url, api_key: None }).unwrap();
        wait_for_screen(&view, "Could not connect to the server.").await;
        view.handle_input(Key::new(KeyCode::Down, KeyModifiers::NONE));
        view.handle_input(Key::new(KeyCode::Enter, KeyModifiers::NONE));
        for _ in 0..200 {
            if session.is_finished() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("Close did not end the session");
    }

    #[test]
    fn apply_catalog_replaces_the_chat_models_in_the_live_catalog() {
        let mut router = crate::provider::ProviderRouter::from_env_with(|_| None);
        let mut models = pi_ai::Models::new();
        let server = LlamaServer {
            url: "http://127.0.0.1:9".to_string(),
            api_key: None,
        };
        let info = |id: &str, status: &str| LlamaModelInfo {
            id: id.into(),
            status: LlamaStatus {
                value: status.into(),
                ..LlamaStatus::default()
            },
            ..LlamaModelInfo::default()
        };
        let provider = pi_protocol::ProviderId::new(LLAMA_PROVIDER_ID);
        apply_catalog(
            &mut router,
            &mut models,
            &server,
            &[info("a", "loaded"), info("b", "unloaded")],
            false,
        )
        .unwrap();
        assert!(models.get_model(&provider, "a").is_some());
        assert!(models.get_model(&provider, "b").is_none());
        apply_catalog(
            &mut router,
            &mut models,
            &server,
            &[info("b", "loaded")],
            false,
        )
        .unwrap();
        assert!(models.get_model(&provider, "a").is_none());
        assert!(models.get_model(&provider, "b").is_some());
        apply_catalog(
            &mut router,
            &mut models,
            &server,
            &[info("b", "unloaded")],
            false,
        )
        .unwrap();
        assert!(models.get_model(&provider, "b").is_none());
    }
}
