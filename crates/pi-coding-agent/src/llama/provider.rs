//! llama.cpp as a model provider (upstream `extensions/llama/provider.ts`):
//! which catalog entries are selectable and how each becomes a model.
//!
//! Upstream also publishes `classifier` models (`llama-cpp-classify`,
//! `typesafe-system-one`). They are produced as separate JSON rows
//! ([`classifier_models`]) because the chat catalog has no classifier model
//! type; decision-only models are dropped from the chat list exactly as
//! upstream drops them from `getModels()`. [`login`] is the `/login llama.cpp`
//! prompt flow.

use std::collections::HashMap;

use serde_json::{json, Value};

use pi_ai::auth::{ApiKeyCredential, AuthError, AuthInteraction, AuthPrompt, ProviderEnv};

use super::client::{
    llama_inference_url, normalize_llama_server_url, LlamaClient, LlamaModelInfo, LlamaServerProps,
};

/// Provider id.
pub const LLAMA_PROVIDER_ID: &str = "llama.cpp";
/// Where `llama-server` listens by default (shown as the login placeholder).
pub const DEFAULT_LLAMA_SERVER_URL: &str = "http://127.0.0.1:8080";
const FALLBACK_CONTEXT_WINDOW: u64 = 128_000;

/// Whether a catalog entry can be routed to right now.
pub fn model_is_selectable(model: &LlamaModelInfo, router_autoload: bool) -> bool {
    match model.status.value.as_str() {
        "loaded" => true,
        // Idle-slept models are woken by the next request.
        "sleeping" => true,
        // An unloaded preset is routable only when router autoload can load it.
        "unloaded" => {
            router_autoload && !model.status.failed && model.source.as_deref() == Some("preset")
        }
        _ => false,
    }
}

/// `--ctx-size N` / `-c N` / `-ctx N` from the model's launch arguments.
pub fn configured_context_window(model: &LlamaModelInfo) -> Option<u64> {
    let args = &model.status.args;
    args.windows(2).find_map(|pair| {
        matches!(pair[0].as_str(), "--ctx-size" | "-c" | "-ctx")
            .then(|| pair[1].parse::<u64>().ok().filter(|n| *n > 0))
            .flatten()
    })
}

/// Runtime `n_ctx`, else launch args, else the cached value, else training
/// context, else 128000.
pub fn context_window_of(model: &LlamaModelInfo, cached: Option<u64>) -> u64 {
    let meta = model.meta.as_ref();
    meta.and_then(|m| m.n_ctx)
        .filter(|n| *n > 0)
        .or_else(|| configured_context_window(model))
        .or(cached.filter(|n| *n > 0))
        .or_else(|| meta.and_then(|m| m.n_ctx_train).filter(|n| *n > 0))
        .unwrap_or(FALLBACK_CONTEXT_WINDOW)
}

/// A native decision model (`decisions` in `output_modalities`).
pub fn is_decision_model(model: &LlamaModelInfo) -> bool {
    model
        .architecture
        .as_ref()
        .is_some_and(|a| a.output_modalities.iter().any(|m| m == "decisions"))
}

/// Decision-only models cannot generate text and are not listed for chat.
pub fn is_chat_model(model: &LlamaModelInfo) -> bool {
    !is_decision_model(model)
        || model
            .architecture
            .as_ref()
            .is_some_and(|a| a.output_modalities.iter().any(|m| m == "text"))
}

/// The model as upstream's `Model<"openai-completions">` JSON.
pub fn to_model_json(
    model: &LlamaModelInfo,
    server_url: &str,
    props: Option<&LlamaServerProps>,
    cached_context_window: Option<u64>,
) -> Result<Value, String> {
    let context_window = context_window_of(model, cached_context_window);
    let reasoning = props
        .and_then(|p| p.chat_template.as_deref())
        .is_some_and(|t| t.contains("enable_thinking"));
    let image = model
        .architecture
        .as_ref()
        .is_some_and(|a| a.input_modalities.iter().any(|m| m == "image"));
    let mut compat = json!({
        "supportsStore": false,
        "supportsDeveloperRole": false,
        "supportsReasoningEffort": false,
        "supportsUsageInStreaming": true,
        "supportsStrictMode": false,
        "maxTokensField": "max_tokens",
    });
    let mut value = json!({
        "id": model.id,
        "name": model.id,
        "api": "openai-completions",
        "provider": LLAMA_PROVIDER_ID,
        "baseUrl": llama_inference_url(server_url)?,
        "reasoning": reasoning,
        "input": if image { json!(["text", "image"]) } else { json!(["text"]) },
        "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 },
        "contextWindow": context_window,
        "maxTokens": context_window,
    });
    if reasoning {
        compat["thinkingFormat"] = json!("qwen-chat-template");
        value["thinkingLevelMap"] = json!({
            "off": "off", "minimal": null, "low": null,
            "medium": "medium", "high": null, "xhigh": null
        });
    }
    value["compat"] = compat;
    Ok(value)
}

/// Chat models of the selectable entries, without any chat-template probe
/// (upstream `setCatalog`).
pub fn catalog_models(
    catalog: &[LlamaModelInfo],
    server_url: &str,
    router_autoload: bool,
) -> Result<Vec<Value>, String> {
    catalog
        .iter()
        .filter(|m| model_is_selectable(m, router_autoload))
        .filter(|m| is_chat_model(m))
        .map(|m| to_model_json(m, server_url, None, None))
        .collect()
}

/// The model as upstream's `ClassifierModel` JSON. A decision model answers
/// natively through `/v1/systemone` (`typesafe-system-one`); a chat model
/// falls back to `llama-cpp-classify` against the management URL.
pub fn to_classifier_json(
    model: &LlamaModelInfo,
    server_url: &str,
    cached_context_window: Option<u64>,
) -> Result<Value, String> {
    let decision = is_decision_model(model);
    Ok(json!({
        "id": model.id,
        "name": model.id,
        "api": if decision { "typesafe-system-one" } else { "llama-cpp-classify" },
        "provider": LLAMA_PROVIDER_ID,
        "baseUrl": if decision { llama_inference_url(server_url)? } else { server_url.to_string() },
        "input": ["text"],
        "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 },
        "contextWindow": context_window_of(model, cached_context_window),
    }))
}

/// Classifier rows for every selectable entry, decision models included
/// (upstream `setCatalog`'s `classifiers`).
pub fn classifier_models(
    catalog: &[LlamaModelInfo],
    server_url: &str,
    router_autoload: bool,
) -> Result<Vec<Value>, String> {
    catalog
        .iter()
        .filter(|m| model_is_selectable(m, router_autoload))
        .map(|m| to_classifier_json(m, server_url, None))
        .collect()
}

/// `/login llama.cpp` (upstream `auth.apiKey.login`): ask for the server URL
/// and an optional key, verify the server answers `GET /models`, and return
/// the credential that `resolve_server` reads back
/// (`env.LLAMA_BASE_URL`, optional `key`).
pub async fn login(
    interaction: &dyn AuthInteraction,
    env_base_url: Option<&str>,
) -> Result<ApiKeyCredential, AuthError> {
    let fallback = env_base_url
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .unwrap_or(DEFAULT_LLAMA_SERVER_URL);
    let entered = interaction
        .prompt(AuthPrompt::Text {
            signal: None,
            message: "llama.cpp server URL".to_string(),
            placeholder: Some(fallback.to_string()),
        })
        .await?;
    let entered = entered.trim();
    let server_url = normalize_llama_server_url(if entered.is_empty() {
        fallback
    } else {
        entered
    })
    .map_err(AuthError::Store)?;
    let api_key = interaction
        .prompt(AuthPrompt::Secret {
            signal: None,
            message: "API key (optional)".to_string(),
            placeholder: None,
        })
        .await?
        .trim()
        .to_string();
    let client = LlamaClient::new(&server_url, Some(api_key.clone())).map_err(AuthError::Store)?;
    client.list(false).await.map_err(AuthError::Store)?;
    let mut env = ProviderEnv::new();
    env.insert("LLAMA_BASE_URL".to_string(), server_url);
    Ok(ApiKeyCredential {
        key: (!api_key.is_empty()).then_some(api_key),
        env: Some(env),
    })
}

/// Whether the router loads preset models on demand (`GET /props`), which
/// makes unloaded presets selectable. Only asked when a preset is present.
pub async fn router_autoload_enabled(client: &LlamaClient, catalog: &[LlamaModelInfo]) -> bool {
    if !catalog
        .iter()
        .any(|m| m.status.value == "unloaded" && m.source.as_deref() == Some("preset"))
    {
        return false;
    }
    client
        .props(None)
        .await
        .map(|p| p.models_autoload == Some(true))
        .unwrap_or(false)
}

/// Query the server (upstream `refreshModels` network path): list, check
/// router autoload, and for *loaded* models read the chat template to detect
/// thinking support. Unloaded and sleeping models are not probed, because
/// that would load or wake them. `cached_context_windows` carries the
/// previous run's values for models whose runtime context is unknown.
pub async fn discover_models(
    client: &LlamaClient,
    cached_context_windows: &HashMap<String, u64>,
) -> Result<Vec<Value>, String> {
    let catalog = client.list(false).await?;
    let autoload = router_autoload_enabled(client, &catalog).await;
    chat_models_of(client, &catalog, autoload, cached_context_windows).await
}

/// [`discover_models`] over an already-read `catalog`.
pub async fn chat_models_of(
    client: &LlamaClient,
    catalog: &[LlamaModelInfo],
    autoload: bool,
    cached_context_windows: &HashMap<String, u64>,
) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for model in catalog
        .iter()
        .filter(|m| model_is_selectable(m, autoload) && is_chat_model(m))
    {
        let cached = cached_context_windows.get(&model.id).copied();
        let props = if model.status.value == "loaded" {
            Some(client.props(Some(&model.id)).await?)
        } else {
            None
        };
        out.push(to_model_json(
            model,
            client.server_url(),
            props.as_ref(),
            cached,
        )?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llama::client::{LlamaArchitecture, LlamaMeta, LlamaStatus};

    fn info(id: &str, status: &str) -> LlamaModelInfo {
        LlamaModelInfo {
            id: id.into(),
            status: LlamaStatus {
                value: status.into(),
                ..LlamaStatus::default()
            },
            ..LlamaModelInfo::default()
        }
    }

    #[test]
    fn loaded_and_sleeping_models_are_selectable() {
        let mut loaded = info("loaded", "loaded");
        loaded.status.args = vec!["llama-server".into(), "--n-gpu-layers".into(), "999".into()];
        loaded.meta = Some(LlamaMeta {
            n_ctx: Some(65536),
            n_ctx_train: Some(131072),
            size: None,
        });
        loaded.architecture = Some(LlamaArchitecture {
            input_modalities: vec!["text".into(), "image".into()],
            output_modalities: vec![],
        });
        let catalog = [
            loaded,
            info("sleeping", "sleeping"),
            info("unloaded", "unloaded"),
            info("loading", "loading"),
        ];
        let models = catalog_models(&catalog, "http://localhost:8080/v1", false).unwrap();
        let ids: Vec<_> = models.iter().map(|m| m["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["loaded", "sleeping"]);
        assert_eq!(models[0]["baseUrl"], "http://localhost:8080/v1");
        assert_eq!(models[0]["contextWindow"], 65536);
        assert_eq!(models[0]["input"], json!(["text", "image"]));
        assert_eq!(models[1]["contextWindow"], FALLBACK_CONTEXT_WINDOW);
        assert_eq!(models[0]["compat"]["maxTokensField"], "max_tokens");
    }

    #[test]
    fn unloaded_presets_need_router_autoload() {
        let mut preset = info("preset", "unloaded");
        preset.source = Some("preset".into());
        assert!(!model_is_selectable(&preset, false));
        assert!(model_is_selectable(&preset, true));
        preset.status.failed = true;
        assert!(!model_is_selectable(&preset, true));
        let mut cached = info("cache", "unloaded");
        cached.source = Some("cache".into());
        assert!(!model_is_selectable(&cached, true));
    }

    #[test]
    fn context_window_prefers_runtime_then_args_then_cache_then_training() {
        let mut m = info("m", "unloaded");
        m.meta = Some(LlamaMeta {
            n_ctx: None,
            n_ctx_train: Some(4096),
            size: None,
        });
        assert_eq!(context_window_of(&m, None), 4096);
        assert_eq!(context_window_of(&m, Some(8192)), 8192);
        m.status.args = vec!["-c".into(), "16384".into()];
        assert_eq!(context_window_of(&m, Some(8192)), 16384);
        m.meta.as_mut().unwrap().n_ctx = Some(2048);
        assert_eq!(context_window_of(&m, None), 2048);
    }

    #[test]
    fn thinking_support_follows_the_chat_template() {
        let m = info("m", "loaded");
        let props = LlamaServerProps {
            models_autoload: None,
            chat_template: Some("{% if enable_thinking %}".into()),
        };
        let value = to_model_json(&m, "http://h:1", Some(&props), None).unwrap();
        assert_eq!(value["reasoning"], true);
        assert_eq!(value["compat"]["thinkingFormat"], "qwen-chat-template");
        assert_eq!(value["thinkingLevelMap"]["medium"], "medium");
        let plain = to_model_json(&m, "http://h:1", None, None).unwrap();
        assert_eq!(plain["reasoning"], false);
        assert!(plain.get("thinkingLevelMap").is_none());
    }

    #[test]
    fn decision_only_models_are_not_chat_models() {
        let mut m = info("d", "loaded");
        m.architecture = Some(LlamaArchitecture {
            input_modalities: vec![],
            output_modalities: vec!["decisions".into()],
        });
        assert!(is_decision_model(&m));
        assert!(!is_chat_model(&m));
        m.architecture
            .as_mut()
            .unwrap()
            .output_modalities
            .push("text".into());
        assert!(is_chat_model(&m));
    }
}
