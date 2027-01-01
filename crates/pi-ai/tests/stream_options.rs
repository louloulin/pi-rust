//! `SimpleStreamOptions` fields added for upstream `StreamOptions` parity
//! (`onPayload`, `samplingParams`, `metadata`, `env`, `timeoutMs`, injected
//! HTTP client) and the provider attribution headers, against a loopback
//! server.

mod common;

use common::mock_http::{serve, Reply};
use futures::StreamExt;
use pi_ai::providers::anthropic::AnthropicProvider;
use pi_ai::providers::azure_openai_responses::AzureOpenAiResponsesProvider;
use pi_ai::providers::openai::OpenAiProvider;
use pi_ai::{
    register_model_meta, ModelMeta, PayloadHook, SimpleStreamOptions, StreamError, StreamFn,
    ThinkingLevel,
};
use pi_protocol::{Api, Context, Model, ProviderId};
use serde_json::json;

fn model(provider: &str, id: &str, api: Api) -> Model {
    Model {
        provider: ProviderId::new(provider),
        id: id.to_string(),
        api,
        label: None,
        context_window: 128_000,
        max_output_tokens: 4096,
    }
}

/// Drain a stream, ignoring parse results: these tests only look at the
/// request the server saw.
async fn run(
    provider: &impl StreamFn,
    model: &Model,
    options: &SimpleStreamOptions,
) -> Result<(), StreamError> {
    let mut stream = provider
        .stream_simple(model, &Context::new("sys"), options)
        .await?;
    while stream.next().await.is_some() {}
    Ok(())
}

fn done() -> Reply {
    Reply::sse("data: [DONE]\n\n")
}

#[tokio::test]
async fn on_payload_replaces_the_wire_body() {
    let (base, seen) = serve(vec![done()]).await;
    let provider = OpenAiProvider::with_base_url("k", base);
    let options = SimpleStreamOptions {
        on_payload: Some(PayloadHook::sync(|payload, model| {
            let mut payload = payload.clone();
            payload["injected_for"] = json!(model.id);
            payload["stream"] = json!(true);
            Some(payload)
        })),
        ..Default::default()
    };
    run(
        &provider,
        &model("custom", "m-1", Api::OpenAiChatCompletions),
        &options,
    )
    .await
    .unwrap();
    let body = seen.lock().unwrap()[0].json();
    assert_eq!(body["injected_for"], "m-1");
    assert_eq!(body["model"], "m-1");
}

#[tokio::test]
async fn sampling_params_layer_model_thinking_level_and_request() {
    let (base, seen) = serve(vec![done()]).await;
    let provider = OpenAiProvider::with_base_url("k", base);
    let object = |value: serde_json::Value| value.as_object().cloned().unwrap();
    let mut meta = ModelMeta {
        reasoning: Some(true),
        sampling_params: object(json!({"top_k": 20, "min_p": 0.1})),
        ..ModelMeta::default()
    };
    meta.sampling_params_by_thinking_level
        .insert(ThinkingLevel::High, object(json!({"top_k": 40})));
    register_model_meta("sampling-test", "qwen", meta);

    let options = SimpleStreamOptions {
        temperature: Some(0.2),
        reasoning: Some(ThinkingLevel::High),
        // Overrides the named `temperature` field and the model's `min_p`.
        sampling_params: Some(object(
            json!({"temperature": 0.9, "min_p": 0.5, "repetition_penalty": 1.1}),
        )),
        ..Default::default()
    };
    run(
        &provider,
        &model("sampling-test", "qwen", Api::OpenAiChatCompletions),
        &options,
    )
    .await
    .unwrap();
    let body = seen.lock().unwrap()[0].json();
    assert_eq!(body["top_k"], 40);
    assert_eq!(body["min_p"], 0.5);
    assert_eq!(body["repetition_penalty"], 1.1);
    assert_eq!(body["temperature"], 0.9);
}

#[tokio::test]
async fn attribution_headers_follow_the_provider_and_callers_win() {
    if std::env::var("PI_TELEMETRY").is_ok() {
        return; // PI_TELEMETRY overrides the setting this test relies on.
    }
    pi_ai::http::set_install_telemetry_enabled(true);

    let (base, seen) = serve(vec![done(), done(), done()]).await;
    let provider = OpenAiProvider::with_base_url("k", base);

    // OpenRouter by provider id.
    run(
        &provider,
        &model("openrouter", "m", Api::OpenAiChatCompletions),
        &SimpleStreamOptions::default(),
    )
    .await
    .unwrap();
    // Caller header replaces one, `None` suppresses another.
    let mut options = SimpleStreamOptions::default();
    options
        .headers
        .insert("X-OpenRouter-Title".into(), Some("mine".into()));
    options.headers.insert("HTTP-Referer".into(), None);
    run(
        &provider,
        &model("openrouter", "m", Api::OpenAiChatCompletions),
        &options,
    )
    .await
    .unwrap();
    // opencode gets the session pair, and nothing from OpenRouter.
    let options = SimpleStreamOptions {
        session_id: Some("sess-9".into()),
        ..Default::default()
    };
    run(
        &provider,
        &model("opencode", "m", Api::OpenAiChatCompletions),
        &options,
    )
    .await
    .unwrap();

    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].headers["http-referer"], "https://pi.dev");
    assert_eq!(seen[0].headers["x-openrouter-title"], "pi");
    assert_eq!(seen[0].headers["x-openrouter-categories"], "cli-agent");
    assert_eq!(seen[1].headers["x-openrouter-title"], "mine");
    assert!(!seen[1].headers.contains_key("http-referer"));
    assert_eq!(seen[2].headers["x-opencode-session"], "sess-9");
    assert_eq!(seen[2].headers["x-opencode-client"], "pi");
    assert!(!seen[2].headers.contains_key("x-openrouter-title"));
}

#[tokio::test]
async fn timeout_ms_bounds_the_wait_for_response_headers() {
    let (base, _seen) = serve(vec![done().delayed(2_000)]).await;
    let provider = OpenAiProvider::with_base_url("k", base);
    let options = SimpleStreamOptions {
        timeout_ms: Some(100),
        ..Default::default()
    };
    let error = run(
        &provider,
        &model("custom", "m", Api::OpenAiChatCompletions),
        &options,
    )
    .await
    .expect_err("must time out");
    assert!(matches!(error, StreamError::Timeout(100)), "{error:?}");
    assert_eq!(error.to_string(), "Request timed out after 100ms");
    // Timeouts are retryable, like any transport failure.
    assert!(pi_ai::retry::is_retryable_stream_error(&error));
}

#[tokio::test]
async fn an_injected_http_client_carries_the_request() {
    let (base, seen) = serve(vec![done()]).await;
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("x-injected", "yes".parse().unwrap());
    let client = reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap();
    let provider = OpenAiProvider::with_base_url("k", base);
    let options = SimpleStreamOptions {
        http_client: Some(client),
        ..Default::default()
    };
    run(
        &provider,
        &model("custom", "m", Api::OpenAiChatCompletions),
        &options,
    )
    .await
    .unwrap();
    assert_eq!(seen.lock().unwrap()[0].headers["x-injected"], "yes");
}

#[tokio::test]
async fn anthropic_forwards_only_a_string_user_id_from_metadata() {
    let (base, seen) = serve(vec![done(), done()]).await;
    let provider = AnthropicProvider::with_base_url("sk-ant-api03-x", base);
    let model = model("anthropic", "claude-sonnet-4-5", Api::AnthropicMessages);
    let metadata = |value: serde_json::Value| value.as_object().cloned();
    run(
        &provider,
        &model,
        &SimpleStreamOptions {
            metadata: metadata(json!({"user_id": "u-1", "other": 1})),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    run(
        &provider,
        &model,
        &SimpleStreamOptions {
            metadata: metadata(json!({"user_id": 7})),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].json()["metadata"], json!({"user_id": "u-1"}));
    assert!(seen[1].json().get("metadata").is_none());
}

#[tokio::test]
async fn azure_reads_the_scoped_env_before_the_process_env() {
    let (base, seen) = serve(vec![done()]).await;
    let provider = AzureOpenAiResponsesProvider::new("k", "");
    let options = SimpleStreamOptions {
        env: Some(
            [
                ("AZURE_OPENAI_BASE_URL".to_string(), base),
                (
                    "AZURE_OPENAI_API_VERSION".to_string(),
                    "2024-10-21".to_string(),
                ),
                (
                    "AZURE_OPENAI_DEPLOYMENT_NAME_MAP".to_string(),
                    "gpt-x=prod-x".to_string(),
                ),
            ]
            .into(),
        ),
        ..Default::default()
    };
    run(
        &provider,
        &model("azure", "gpt-x", Api::AzureOpenAiResponses),
        &options,
    )
    .await
    .unwrap();
    let request = seen.lock().unwrap()[0].clone();
    assert_eq!(
        request.path,
        "/deployments/prod-x/responses?api-version=2024-10-21"
    );
    assert_eq!(request.headers["api-key"], "k");
    assert_eq!(request.json()["model"], "prod-x");
}
