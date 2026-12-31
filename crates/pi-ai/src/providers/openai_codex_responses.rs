//! OpenAI Codex Responses provider — the ChatGPT-backend Responses dialect
//! (`POST https://chatgpt.com/backend-api/codex/responses`).
//!
//! Port of `packages/ai/src/api/openai-codex-responses.ts` (SSE and WebSocket
//! transports, see [`super::openai_codex_ws`]).
//! The wire events are the regular Responses events, so the stream is parsed
//! by [`super::openai_responses::parse_sse`]; what differs is the request:
//!
//! | concern        | `openai-responses`            | `openai-codex-responses`                       |
//! |----------------|-------------------------------|-------------------------------------------------|
//! | endpoint       | `{base}/responses`            | `{base}/codex/responses`                        |
//! | auth           | `Authorization: Bearer <key>` | Bearer **OAuth access token** + `chatgpt-account-id` (read from the JWT) |
//! | system prompt  | `developer`/`system` input item | top-level `instructions` (default `You are a helpful assistant.`) |
//! | extra body     | -                             | `text.verbosity=low`, `parallel_tool_calls`, `tool_choice` (default `auto`), `include: [reasoning.encrypted_content]` |
//! | headers        | `session_id`, `x-client-request-id` | `originator: pi`, `OpenAI-Beta: responses=experimental`, `session-id`, `x-client-request-id` |
//!
//! # Deliberate differences from the TypeScript implementation
//!
//! * **WebSocket without continuation.** `SimpleStreamOptions::transport`
//!   (`sse` / `websocket` / `websocket-cached` / `auto`, default `auto`)
//!   selects the transport. WebSocket is tried first and the session falls
//!   back to SSE when it fails before streaming starts, as upstream does. The
//!   per-session connection cache and the `previous_response_id` input-delta
//!   (`websocket-cached`) are not ported: every request sends the full
//!   context over a fresh socket. `auto` skips the WebSocket when an HTTP
//!   proxy is configured, because the socket client cannot tunnel through it.
//! * The SSE body is sent as plain JSON, not zstd-compressed (upstream's
//!   compression is an optimisation the backend does not require).
//! * No internal retry loop: `RetryStreamFn` wraps every adapter, and
//!   `retry_hint_from_headers` supplies `Retry-After` handling.
//! * `service_tier` and the tier-based cost multiplier are not sent (the
//!   options type has no such field).

#![allow(missing_docs)]

use async_trait::async_trait;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use pi_protocol::{Context, Message, Model, Role};
use serde_json::{json, Value};

use crate::stream::AssistantMessageEventStream;
use crate::types::{SimpleStreamOptions, StreamError};
#[cfg(not(target_arch = "wasm32"))]
use crate::utils::error_body::truncate_provider_error_body;
use crate::StreamFn;
#[cfg(not(target_arch = "wasm32"))]
use futures::TryStreamExt;

/// Default ChatGPT backend base URL.
pub const DEFAULT_BASE_URL: &str = "https://chatgpt.com/backend-api";

/// JWT claim that carries the ChatGPT account id.
const JWT_CLAIM_PATH: &str = "https://api.openai.com/auth";

/// Fallback `instructions` when the context has no system prompt.
const DEFAULT_INSTRUCTIONS: &str = "You are a helpful assistant.";

/// OpenAI Codex (ChatGPT subscription) Responses provider.
#[derive(Debug, Clone)]
pub struct OpenAiCodexResponsesProvider {
    /// OAuth access token (a JWT carrying `chatgpt_account_id`).
    pub api_key: String,
    /// Base URL; `/codex/responses` is appended unless already present.
    pub base_url: String,
}

impl OpenAiCodexResponsesProvider {
    /// Provider for the production ChatGPT backend.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self::with_base_url(api_key, DEFAULT_BASE_URL)
    }

    /// Provider for a custom base URL (a local gateway or test server).
    pub fn with_base_url(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: base_url.into(),
        }
    }

    /// The WebSocket transport. `Err` means nothing was streamed yet, so the
    /// caller may fall back to SSE; the connection-limit error is retried once
    /// first (upstream `retriedWebSocketConnectionLimit`).
    #[cfg(not(target_arch = "wasm32"))]
    async fn try_websocket(
        &self,
        model: &Model,
        options: &SimpleStreamOptions,
        url: &str,
        payload: &Value,
        account_id: &str,
        cache_session: Option<&str>,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        use super::openai_codex_ws as ws;
        use std::time::Duration;

        let request_id = cache_session
            .map(crate::cache::clamp_prompt_cache_key)
            .unwrap_or_else(ws::request_id);
        let headers = ws::upgrade_headers(
            crate::http::provider_attribution_headers(
                &model.provider.0,
                &self.base_url,
                crate::cache::session_id(options).as_deref(),
            ),
            &options.headers,
            &self.api_key,
            account_id,
            &request_id,
        );
        let ws_url = ws::websocket_url(url);
        let connect_timeout = options
            .websocket_connect_timeout_ms
            .filter(|ms| *ms > 0)
            .map(Duration::from_millis)
            .unwrap_or(crate::http::CONNECT_TIMEOUT);
        let idle_timeout = options
            .timeout_ms
            .filter(|ms| *ms > 0)
            .map(Duration::from_millis);

        let mut retried_connection_limit = false;
        loop {
            let mut connection = ws::open(
                &ws_url,
                headers.clone(),
                payload,
                connect_timeout,
                idle_timeout,
            );
            let first = match &options.signal {
                Some(signal) => tokio::select! {
                    first = connection.next() => first,
                    () = signal.cancelled() => return Err(StreamError::Aborted),
                },
                None => connection.next().await,
            };
            match first {
                Ok(Some(frame)) if ws::is_connection_limit(&frame) => {
                    if retried_connection_limit {
                        return Err(StreamError::Malformed(ws::CONNECTION_LIMIT_CODE.into()));
                    }
                    retried_connection_limit = true;
                }
                Ok(first) => {
                    return Ok(super::openai_responses::parse_sse(
                        Box::pin(connection.into_sse(first)),
                        model.id.clone(),
                    ))
                }
                Err(failure) => return Err(failure.into_stream_error()),
            }
        }
    }

    /// Build the request body (upstream `buildRequestBody`).
    pub fn build_request(
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) -> Result<Value, StreamError> {
        let meta = crate::model_meta::model_meta(model);
        let effort = crate::reasoning::clamped_level(&meta, options);

        let provider = model.provider.0.clone();
        let normalize = move |id: &str, _: &Message| {
            super::openai_responses::normalize_tool_call_id(&provider, id)
        };
        let transformed =
            crate::transform::transform_messages(&ctx.messages, model, &meta, Some(&normalize));

        // Every system text goes into `instructions`, never into `input`.
        let mut instructions = ctx.system_prompt.clone();
        for msg in transformed.iter().filter(|m| m.role == Role::System) {
            let text = super::openai_responses::join_text(msg);
            if text.trim().is_empty() {
                continue;
            }
            if !instructions.is_empty() {
                instructions.push_str("\n\n");
            }
            instructions.push_str(&text);
        }
        let mut input: Vec<Value> = Vec::with_capacity(transformed.len());
        for (index, msg) in transformed.iter().enumerate() {
            super::openai_responses::append_message(&mut input, msg, model, index)?;
        }

        let cache_session_id = crate::cache::cache_session_id(options)
            .map(|id| crate::cache::clamp_prompt_cache_key(&id));
        let mut body = json!({
            "model": model.id,
            "store": false,
            "stream": true,
            "instructions": if instructions.trim().is_empty() {
                DEFAULT_INSTRUCTIONS.to_string()
            } else {
                instructions
            },
            "input": input,
            "text": {"verbosity": "low"},
            "include": ["reasoning.encrypted_content"],
            "tool_choice": options.tool_choice.map(|c| c.as_str()).unwrap_or("auto"),
            "parallel_tool_calls": true,
        });
        if let Some(key) = cache_session_id {
            body["prompt_cache_key"] = Value::String(key);
        }
        if let Some(temperature) = options.temperature {
            body["temperature"] = json!(temperature);
        }
        if !ctx.tools.is_empty() {
            body["tools"] = Value::Array(
                ctx.tools
                    .iter()
                    .map(|tool| {
                        json!({
                            "type": "function",
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": tool.parameters,
                        })
                    })
                    .collect(),
            );
        }
        // Same effort/off mapping as the public Responses endpoint
        // (`thinkingLevelMap`, `off` -> `none` unless the map says null).
        let reasoning = crate::reasoning::responses_reasoning(&meta, &model.provider.0, effort);
        if let Some(reasoning) = reasoning.reasoning {
            body["reasoning"] = reasoning;
        }
        Ok(body)
    }
}

/// `{base}/codex/responses` (upstream `resolveCodexUrl`).
pub fn resolve_codex_url(base_url: &str) -> String {
    let raw = if base_url.trim().is_empty() {
        DEFAULT_BASE_URL
    } else {
        base_url
    };
    let normalized = raw.trim_end_matches('/');
    if normalized.ends_with("/codex/responses") {
        normalized.to_string()
    } else if normalized.ends_with("/codex") {
        format!("{normalized}/responses")
    } else {
        format!("{normalized}/codex/responses")
    }
}

/// Read `chatgpt_account_id` from the access-token JWT (upstream
/// `extractAccountId`). The signature is not verified: the id is only echoed
/// back in a header, and the server validates the token itself.
pub fn extract_account_id(token: &str) -> Result<String, StreamError> {
    let fail = || StreamError::Malformed("Failed to extract accountId from token".to_string());
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(fail());
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(parts[1].trim_end_matches('=').as_bytes())
        .map_err(|_| fail())?;
    let payload: Value = serde_json::from_slice(&bytes).map_err(|_| fail())?;
    payload
        .get(JWT_CLAIM_PATH)
        .and_then(|claim| claim.get("chatgpt_account_id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .ok_or_else(fail)
}

/// Turn a non-2xx body into upstream's `parseErrorResponse` message: the
/// `error.message`, or a friendly usage-limit text for quota errors.
pub fn friendly_error_message(status: u16, raw: &str) -> String {
    let mut message = if raw.is_empty() {
        "Request failed".to_string()
    } else {
        raw.to_string()
    };
    let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
        return message;
    };
    let Some(err) = parsed.get("error").filter(|e| e.is_object()) else {
        return message;
    };
    let text = |key: &str| err.get(key).and_then(Value::as_str).unwrap_or_default();
    let code = if text("code").is_empty() {
        text("type")
    } else {
        text("code")
    };
    let limit_code = [
        "usage_limit_reached",
        "usage_not_included",
        "rate_limit_exceeded",
    ]
    .iter()
    .any(|needle| code.to_ascii_lowercase().contains(needle));
    let mut friendly = None;
    if limit_code || status == 429 {
        let plan = match text("plan_type") {
            "" => String::new(),
            plan => format!(" ({} plan)", plan.to_lowercase()),
        };
        let when = err
            .get("resets_at")
            .and_then(Value::as_f64)
            .map(|resets_at| {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as f64)
                    .unwrap_or(0.0);
                let mins = ((resets_at * 1000.0 - now_ms) / 60_000.0).round().max(0.0);
                format!(" Try again in ~{mins} min.")
            })
            .unwrap_or_default();
        friendly = Some(
            format!("You have hit your ChatGPT usage limit{plan}.{when}")
                .trim()
                .to_string(),
        );
    }
    match (text("message"), friendly) {
        ("", Some(friendly)) => friendly,
        ("", None) => message,
        (api_message, _) => {
            message = api_message.to_string();
            message
        }
    }
}

#[async_trait]
impl StreamFn for OpenAiCodexResponsesProvider {
    async fn stream_simple(
        &self,
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        if self.api_key.is_empty() {
            return Err(StreamError::Malformed(format!(
                "No API key for provider: {}",
                model.provider.0
            )));
        }
        let account_id = extract_account_id(&self.api_key)?;
        let body = Self::build_request(model, ctx, options)?;

        #[cfg(not(target_arch = "wasm32"))]
        {
            use crate::types::Transport;

            // `onPayload` sees the body once; both transports send its result.
            let payload = crate::http::finish_payload(body, model, options, false).await;
            let url = resolve_codex_url(&self.base_url);
            let transport = options.transport.unwrap_or(Transport::Auto);
            let cache_session = crate::cache::cache_session_id(options);

            // WebSocket first (upstream default `auto`), SSE when it is
            // disabled, unsupported here, or failed before streaming began.
            let websocket_wanted = transport != Transport::Sse
                && !super::openai_codex_ws::sse_fallback_active(cache_session.as_deref())
                // `tungstenite` cannot tunnel through an HTTP proxy.
                && !(transport == Transport::Auto && crate::http::proxy_configured());
            if websocket_wanted {
                match self
                    .try_websocket(
                        model,
                        options,
                        &url,
                        &payload,
                        &account_id,
                        cache_session.as_deref(),
                    )
                    .await
                {
                    Ok(stream) => return Ok(stream),
                    Err(error @ StreamError::Aborted) => return Err(error),
                    Err(_) => {
                        // Transport failure before the first event: the
                        // session stays on SSE from now on (upstream
                        // `recordWebSocketFailure`).
                        super::openai_codex_ws::record_sse_fallback(cache_session.as_deref());
                    }
                }
            }

            let mut request = crate::http::client_for(options)
                .post(&url)
                .header("originator", "pi")
                .header(
                    reqwest::header::USER_AGENT,
                    crate::utils::pi_user_agent::get_pi_user_agent(),
                )
                .header("OpenAI-Beta", "responses=experimental")
                .header(reqwest::header::ACCEPT, "text/event-stream")
                .header(reqwest::header::CONTENT_TYPE, "application/json");
            if let Some(session_id) = cache_session
                .as_deref()
                .map(crate::cache::clamp_prompt_cache_key)
            {
                request = request
                    .header("session-id", session_id.clone())
                    .header("x-client-request-id", session_id);
            }
            let request = crate::http::with_attribution_headers(
                request,
                &model.provider.0,
                &self.base_url,
                options,
            );
            let request = crate::http::with_option_headers(request, &options.headers)
                .bearer_auth(&self.api_key)
                .header("chatgpt-account-id", account_id);
            let response = crate::http::send(request.json(&payload), options).await?;
            let status = response.status();
            if !status.is_success() {
                let hint = crate::retry::retry_hint_from_headers(response.headers());
                let raw = response.text().await.unwrap_or_default();
                let message = friendly_error_message(status.as_u16(), &raw);
                return Err(StreamError::provider_with_hint(
                    status.as_u16(),
                    truncate_provider_error_body(&message),
                    hint,
                ));
            }
            let mapped = response.bytes_stream().map_err(StreamError::Transport);
            Ok(super::openai_responses::parse_sse(
                Box::pin(mapped),
                model.id.clone(),
            ))
        }

        #[cfg(target_arch = "wasm32")]
        {
            let _ = (account_id, body);
            Err(StreamError::Malformed(
                "OpenAiCodexResponsesProvider is not implemented for wasm32-unknown-unknown".into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_protocol::ProviderId;

    fn model() -> Model {
        Model {
            provider: ProviderId::new("openai-codex"),
            id: "gpt-5.1-codex".to_string(),
            api: pi_protocol::Api::OpenAiCodexResponses,
            label: None,
            context_window: 0,
            max_output_tokens: 0,
        }
    }

    fn token(account: &str) -> String {
        let payload = URL_SAFE_NO_PAD.encode(
            json!({JWT_CLAIM_PATH: {"chatgpt_account_id": account}})
                .to_string()
                .as_bytes(),
        );
        format!("h.{payload}.s")
    }

    #[test]
    fn url_resolution_appends_the_codex_path_once() {
        assert_eq!(
            resolve_codex_url("https://chatgpt.com/backend-api/"),
            "https://chatgpt.com/backend-api/codex/responses"
        );
        assert_eq!(
            resolve_codex_url("https://x/codex"),
            "https://x/codex/responses"
        );
        assert_eq!(
            resolve_codex_url("https://x/codex/responses"),
            "https://x/codex/responses"
        );
        assert_eq!(
            resolve_codex_url(""),
            "https://chatgpt.com/backend-api/codex/responses"
        );
    }

    #[test]
    fn account_id_is_read_from_the_jwt() {
        assert_eq!(extract_account_id(&token("acct_1")).unwrap(), "acct_1");
        assert!(extract_account_id("not-a-jwt").is_err());
    }

    #[test]
    fn request_uses_instructions_and_codex_defaults() {
        let ctx = Context::new("be brief");
        let body = OpenAiCodexResponsesProvider::build_request(
            &model(),
            &ctx,
            &SimpleStreamOptions::default(),
        )
        .unwrap();
        assert_eq!(body["instructions"], "be brief");
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert_eq!(body["tool_choice"], "auto");
        assert_eq!(body["text"]["verbosity"], "low");
        assert_eq!(body["include"][0], "reasoning.encrypted_content");
        let empty = OpenAiCodexResponsesProvider::build_request(
            &model(),
            &Context::new(""),
            &SimpleStreamOptions::default(),
        )
        .unwrap();
        assert_eq!(empty["instructions"], DEFAULT_INSTRUCTIONS);
    }

    #[test]
    fn usage_limit_errors_get_a_friendly_message() {
        let raw = r#"{"error":{"code":"usage_limit_reached","plan_type":"PLUS"}}"#;
        let message = friendly_error_message(429, raw);
        assert!(message.starts_with("You have hit your ChatGPT usage limit (plus plan)."));
        assert_eq!(
            friendly_error_message(500, r#"{"error":{"message":"boom"}}"#),
            "boom"
        );
        assert_eq!(friendly_error_message(500, "plain"), "plain");
    }
}
