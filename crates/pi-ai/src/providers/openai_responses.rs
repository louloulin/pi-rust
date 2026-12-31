//! OpenAI Responses provider — the modern `POST /v1/responses` endpoint.
//!
//! [`Api::OpenAiResponses`](pi_protocol::Api::OpenAiResponses) is a
//! different wire protocol from Chat Completions, not a variant of it:
//!
//! | concern        | Chat Completions                     | Responses                                        |
//! |----------------|--------------------------------------|--------------------------------------------------|
//! | conversation   | `messages[]` with `role` + `content` | `input[]` of typed items (`message`, `function_call`, `function_call_output`) |
//! | tools          | nested `{type:"function", function:{…}}` | flat `{type:"function", name, description, parameters}` |
//! | tool call      | assistant `tool_calls[]` + `role:"tool"` turn | `function_call` item + separate `function_call_output` item |
//! | system prompt  | `role:"system"` message               | `role:"system"`/`"developer"` *item* in `input[]` |
//! | streaming      | `choices[].delta` chunks              | one event per change (`response.output_text.delta`, …) |
//! | reasoning      | none                                  | `response.reasoning_summary_text.delta`           |
//! | usage          | `usage.prompt_tokens`                 | `response.usage.input_tokens`                     |
//!
//! The upstream TypeScript port has both adapters
//! (`packages/ai/src/api/openai-responses.ts` and
//! `openai-responses-shared.ts`); this module closes the Rust gap where
//! `pi-coding-agent`'s router returned "no streaming adapter" for that
//! [`Api`](pi_protocol::Api).
//!
//! # Mapping table
//!
//! | wire event                                            | Rust event                                        |
//! |-------------------------------------------------------|---------------------------------------------------|
//! | *first* chunk of any kind                             | [`AssistantMessageEvent::Start`]                  |
//! | `response.output_text.delta`                          | [`AssistantMessageEvent::TextDelta`]              |
//! | `response.refusal.delta`                              | [`AssistantMessageEvent::TextDelta`]              |
//! | `response.reasoning_summary_text.delta`               | [`AssistantMessageEvent::ThinkingDelta`]          |
//! | `response.reasoning_text.delta`                       | [`AssistantMessageEvent::ThinkingDelta`]          |
//! | `response.output_item.added` (`function_call`)        | [`AssistantMessageEvent::ToolCallDelta`] (id/name) |
//! | `response.function_call_arguments.delta`              | [`AssistantMessageEvent::ToolCallDelta`] (args)   |
//! | `response.completed` / `response.incomplete`          | [`AssistantMessageEvent::Done`]                   |
//! | `response.failed` / `error`                           | `Err(`[`StreamError::Malformed`]`)`               |
//! | `data: [DONE]`                                        | *(ignored — the `response.completed` event ends the stream)* |
//!
//! # Deliberate simplifications vs. the TS port
//!
//! * Reasoning is stored as [`Content::Thinking`] whose signature is the
//!   whole reasoning item (JSON, incl. `encrypted_content`), and replayed
//!   verbatim for the same model, as upstream does.
//! * `reasoning` / `include`, `prompt_cache_key` / `prompt_cache_retention`
//!   and `tool_choice` follow upstream; `service_tier` is not sent (no
//!   option for it).
//! * Tool-call ids are `call_id|item_id` like upstream, so a rebuild can
//!   echo the `fc_…` item id.
//! * The system prompt is a `developer` item for reasoning models and a
//!   `system` item otherwise (from [`crate::model_meta`]).
//! * SSE `event:` names are ignored — every frame's JSON `type` field is
//!   authoritative and always present, so dispatch reads that instead of
//!   keeping a second state machine in sync with the header line.
//! * `max_output_tokens` is clamped to [`MIN_OUTPUT_TOKENS`] because the
//!   Responses endpoint rejects smaller values.
//!
//! Native targets use `reqwest`; `wasm32-unknown-unknown` has no usable
//! HTTP client in this stage and returns [`StreamError::Malformed`] from
//! every call (same as the other HTTP adapters).

// Wire-format structs below are documented inline via the upstream
// OpenAI reference rather than per-field Rustdoc, mirroring `openai.rs`.
#![allow(missing_docs)]

use std::collections::BTreeMap;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{stream, TryStreamExt};
use pi_protocol::{
    AssistantMessage, AssistantMessageEvent, Content, Context, Message, Model, Role, StopReason,
    TextContent, ToolCall, Usage,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::json_parse::parse_streaming_json;
use crate::stream::AssistantMessageEventStream;
use crate::types::{CacheRetention, SimpleStreamOptions, StreamError};
#[cfg(not(target_arch = "wasm32"))]
use crate::utils::error_body::truncate_provider_error_body;
use crate::StreamFn;

/// Default base URL for the OpenAI Responses API.
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

/// Smallest `max_output_tokens` the Responses endpoint accepts.
pub const MIN_OUTPUT_TOKENS: u32 = 16;

/// OpenAI Responses API provider.
///
/// Construct with [`OpenAiResponsesProvider::new`] for the production
/// endpoint, or [`with_base_url`](OpenAiResponsesProvider::with_base_url)
/// for an Azure deployment or a local gateway.
#[derive(Debug, Clone)]
pub struct OpenAiResponsesProvider {
    /// Bearer token sent in the `Authorization` header.
    pub api_key: String,
    /// Base URL with no trailing slash. Must include the `/v1` prefix.
    pub base_url: String,
}

impl OpenAiResponsesProvider {
    /// Create a provider pointing at the production OpenAI endpoint.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: DEFAULT_BASE_URL.to_string(),
        }
    }

    /// Create a provider pointing at a custom base URL (Azure, proxy, …).
    pub fn with_base_url(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: base_url.into(),
        }
    }

    /// Build the request body for the `/responses` endpoint.
    ///
    /// `stream` only flips the `stream` flag; the caller decides whether
    /// to POST it through [`send_streaming`](Self::send_streaming) or
    /// [`send_once`](Self::send_once).
    pub fn build_request(
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
        stream: bool,
    ) -> Result<ResponsesRequest, StreamError> {
        let meta = crate::model_meta::model_meta(model);
        let effort = crate::reasoning::clamped_level(&meta, options);
        let reasoning_model = meta
            .reasoning
            .or_else(|| super::model_reasoning(&model.provider.0, &model.id))
            .unwrap_or(false);
        // Upstream `instructionRole`: `developer` for reasoning models
        // unless the compat forbids it.
        let instruction_role =
            if reasoning_model && meta.compat_bool("supportsDeveloperRole") != Some(false) {
                "developer"
            } else {
                "system"
            };

        let provider = model.provider.0.clone();
        let normalize = move |id: &str, _: &Message| normalize_tool_call_id(&provider, id);
        let transformed =
            crate::transform::transform_messages(&ctx.messages, model, &meta, Some(&normalize));

        let mut system = ctx.system_prompt.clone();
        for msg in transformed.iter().filter(|m| m.role == Role::System) {
            let text = join_text(msg);
            if text.trim().is_empty() {
                continue;
            }
            if !system.is_empty() {
                system.push_str("\n\n");
            }
            system.push_str(&text);
        }
        let mut input: Vec<Value> = Vec::with_capacity(transformed.len() + 1);
        if !system.is_empty() {
            input.push(serde_json::json!({"role": instruction_role, "content": system}));
        }
        for (index, msg) in transformed.iter().enumerate() {
            append_message(&mut input, msg, model, index)?;
        }
        let tools = if ctx.tools.is_empty() {
            None
        } else {
            Some(
                ctx.tools
                    .iter()
                    .map(|t| ResponsesTool::Function {
                        name: t.name.clone(),
                        description: t.description.clone(),
                        parameters: t.parameters.clone(),
                    })
                    .collect(),
            )
        };

        let retention = crate::cache::resolve_cache_retention(options);
        let supports_long = meta
            .compat_bool("supportsLongCacheRetention")
            .unwrap_or(true);
        let explicit_mode = meta
            .compat_bool("supportsExplicitPromptCacheMode")
            .unwrap_or(false);
        let long = retention == CacheRetention::Long && supports_long;
        let reasoning = crate::reasoning::responses_reasoning(&meta, &model.provider.0, effort);
        let supports_max_output = meta.compat_bool("supportsMaxOutputTokens").unwrap_or(true);
        Ok(ResponsesRequest {
            model: model.id.clone(),
            input,
            tools,
            stream,
            store: false,
            temperature: options.temperature,
            max_output_tokens: options
                .max_tokens
                .filter(|_| supports_max_output)
                .map(|m| m.max(MIN_OUTPUT_TOKENS)),
            prompt_cache_key: (retention != CacheRetention::None)
                .then(|| crate::cache::session_id(options))
                .flatten()
                .map(|id| crate::cache::clamp_prompt_cache_key(&id)),
            prompt_cache_retention: (long && !explicit_mode).then(|| "24h".to_string()),
            prompt_cache_options: if !explicit_mode {
                None
            } else if retention == CacheRetention::None {
                Some(serde_json::json!({"mode": "explicit"}))
            } else if long {
                Some(serde_json::json!({"ttl": "30m"}))
            } else {
                None
            },
            reasoning: reasoning.reasoning,
            include: reasoning
                .include
                .map(|include| include.into_iter().map(str::to_string).collect()),
            tool_choice: options.tool_choice.map(|c| c.as_str().to_string()),
        })
    }

    /// Upstream `createClient` session headers: `session_id` +
    /// `x-client-request-id` (OpenAI) or `x-session-id` (OpenRouter), sent
    /// whenever caching is on and a session id is known.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn decorate(
        mut request: reqwest::RequestBuilder,
        base_url: &str,
        model: &Model,
        options: &SimpleStreamOptions,
    ) -> reqwest::RequestBuilder {
        use crate::cache::SessionAffinityFormat;
        if let Some(session_id) = crate::cache::cache_session_id(options) {
            let meta = crate::model_meta::model_meta(model);
            let format = meta
                .compat_str("sessionAffinityFormat")
                .and_then(SessionAffinityFormat::parse)
                .unwrap_or(
                    if crate::cache::is_openrouter(&model.provider.0, base_url) {
                        SessionAffinityFormat::OpenRouter
                    } else {
                        SessionAffinityFormat::OpenAi
                    },
                );
            for (name, value) in crate::cache::session_affinity_headers(format, &session_id, false)
            {
                request = request.header(name, value);
            }
        }
        let request =
            crate::http::with_attribution_headers(request, &model.provider.0, base_url, options);
        crate::http::with_option_headers(request, &options.headers)
    }
    /// POST `/responses` with `stream: true` and pipe the SSE byte stream
    /// through [`parse_sse`].
    #[cfg(not(target_arch = "wasm32"))]
    async fn send_streaming(
        &self,
        body: &ResponsesRequest,
        model: &Model,
        options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let url = format!("{}/responses", self.base_url.trim_end_matches('/'));
        let client = crate::http::client_for(options);
        let request = client.post(&url).bearer_auth(&self.api_key);
        let request = Self::decorate(request, &self.base_url, model, options);
        let response = crate::http::send_json(request, body, model, options, true).await?;
        let status = response.status();
        if !status.is_success() {
            let hint = crate::retry::retry_hint_from_headers(response.headers());
            let body = response.text().await.unwrap_or_default();
            return Err(StreamError::provider_with_hint(
                status.as_u16(),
                truncate_provider_error_body(&body),
                hint,
            ));
        }
        let model_id = body.model.clone();
        let byte_stream = response.bytes_stream();
        let mapped = byte_stream.map_err(StreamError::Transport);
        Ok(parse_sse(Box::pin(mapped), model_id))
    }

    /// POST `/responses` with `stream: false` and wrap the response into
    /// a single `Done` event.
    #[cfg(not(target_arch = "wasm32"))]
    async fn send_once(
        &self,
        body: &ResponsesRequest,
        model: &Model,
        options: &SimpleStreamOptions,
    ) -> Result<ResponsesResponse, StreamError> {
        let url = format!("{}/responses", self.base_url.trim_end_matches('/'));
        let client = crate::http::client_for(options);
        let request = client.post(&url).bearer_auth(&self.api_key);
        let request = Self::decorate(request, &self.base_url, model, options);
        let response = crate::http::send_json(request, body, model, options, true).await?;
        let status = response.status();
        if !status.is_success() {
            let hint = crate::retry::retry_hint_from_headers(response.headers());
            let body = response.text().await.unwrap_or_default();
            return Err(StreamError::provider_with_hint(
                status.as_u16(),
                truncate_provider_error_body(&body),
                hint,
            ));
        }
        Ok(response.json::<ResponsesResponse>().await?)
    }
}

#[async_trait]
impl StreamFn for OpenAiResponsesProvider {
    async fn stream_simple(
        &self,
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let body = Self::build_request(model, ctx, options, true)?;

        #[cfg(not(target_arch = "wasm32"))]
        {
            match self.send_streaming(&body, model, options).await {
                Ok(stream) => Ok(stream),
                // Some gateways reject `stream: true`. Fall back to a
                // one-shot request so callers still get a Done event.
                Err(StreamError::Provider { status: 400, .. }) => {
                    let model_id = body.model.clone();
                    let non_streaming = Self::build_request(model, ctx, options, false)?;
                    let resp = self.send_once(&non_streaming, model, options).await?;
                    let message = resp.into_assistant_message(&model_id)?;
                    Ok(Box::pin(stream::once(async move {
                        Ok(AssistantMessageEvent::Done {
                            content: message.content,
                            stop_reason: message.stop_reason,
                            usage: message.usage,
                        })
                    })))
                }
                Err(e) => Err(e),
            }
        }

        #[cfg(target_arch = "wasm32")]
        {
            let _ = body;
            Err(StreamError::Malformed(
                "OpenAiResponsesProvider is not yet implemented for wasm32-unknown-unknown".into(),
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// Request: `pi_protocol` context -> Responses `input[]`
// ---------------------------------------------------------------------------

/// Upstream `normalizeToolCallId` (`openai-responses-shared.ts`): ids are
/// `call_id|item_id`; each half is sanitized to 64 characters, and the item
/// id must start with `fc_` (a foreign id is replaced by a hash-derived one).
/// The source of a foreign call is unknown in Rust, so every call that
/// reaches the normalizer (i.e. from another model) gets the hashed item id.
pub(crate) fn normalize_tool_call_id(provider: &str, id: &str) -> String {
    let part = |text: &str| -> String {
        let sanitized: String = crate::transform::sanitize_tool_call_id(text);
        sanitized.trim_end_matches('_').to_string()
    };
    let allowed = matches!(
        provider,
        "openai" | "openai-codex" | "opencode" | "azure-openai-responses" | "azure"
    );
    let Some((call_id, item_id)) = id.split_once('|').filter(|_| allowed) else {
        return part(id);
    };
    let mut item = format!("fc_{}", short_hash(item_id));
    item.truncate(64);
    format!("{}|{item}", part(call_id))
}

/// Eight hex characters of SHA-256, a stand-in for upstream's `shortHash`.
fn short_hash(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Append the items a single [`Message`] turns into (upstream
/// `convertResponsesMessages`). Assistant blocks keep their order:
/// replayed reasoning items, `message` items and `function_call` items.
pub(crate) fn append_message(
    input: &mut Vec<Value>,
    msg: &Message,
    model: &Model,
    msg_index: usize,
) -> Result<(), StreamError> {
    match msg.role {
        // Folded into the leading instruction message.
        Role::System => Ok(()),
        Role::User => {
            let content: Vec<Value> = msg
                .content
                .iter()
                .filter_map(|block| match block {
                    Content::Text(t) => {
                        Some(serde_json::json!({"type": "input_text", "text": t.text}))
                    }
                    Content::Image(image) => Some(serde_json::json!({
                        "type": "input_image",
                        "detail": "auto",
                        "image_url": format!("data:{};base64,{}", image.mime_type, image.data),
                    })),
                    _ => None,
                })
                .collect();
            if !content.is_empty() {
                input.push(serde_json::json!({"role": "user", "content": content}));
            }
            Ok(())
        }
        Role::Assistant => {
            let same_model = crate::transform::is_same_model(msg, model);
            let mut text_index = 0;
            for block in &msg.content {
                match block {
                    Content::Thinking(thinking) => {
                        // The signature is the serialized reasoning item.
                        if let Some(item) = thinking
                            .signature
                            .as_deref()
                            .and_then(|s| serde_json::from_str::<Value>(s).ok())
                            .filter(|item| {
                                item.get("type").and_then(Value::as_str) == Some("reasoning")
                            })
                        {
                            input.push(item);
                        }
                    }
                    Content::Text(t) => {
                        let id = if text_index == 0 {
                            format!("msg_pi_{msg_index}")
                        } else {
                            format!("msg_pi_{msg_index}_{text_index}")
                        };
                        text_index += 1;
                        input.push(serde_json::json!({
                            "type": "message",
                            "role": "assistant",
                            "content": [{"type": "output_text", "text": t.text, "annotations": []}],
                            "status": "completed",
                            "id": id,
                        }));
                    }
                    Content::ToolCall(call) => {
                        let (call_id, item_id) = match call.id.split_once('|') {
                            Some((call_id, item_id)) => (call_id, Some(item_id)),
                            None => (call.id.as_str(), None),
                        };
                        let arguments = serde_json::to_string(&call.arguments)
                            .map_err(|e| StreamError::Malformed(e.to_string()))?;
                        let mut item = serde_json::json!({
                            "type": "function_call",
                            "call_id": call_id,
                            "name": call.name,
                            "arguments": arguments,
                        });
                        // Only an `fc_` id from this model can be paired with
                        // its replayed reasoning item.
                        if let Some(item_id) =
                            item_id.filter(|id| same_model && id.starts_with("fc_"))
                        {
                            item["id"] = Value::String(item_id.to_string());
                        }
                        input.push(item);
                    }
                    Content::Image(_) | Content::ToolResult(_) => {}
                }
            }
            Ok(())
        }
        Role::Tool => {
            // `added_tool_names` is not projected: upstream follows a
            // `function_call_output` with an `additional_tools` item only
            // for models whose compat enables it. The names remain on the
            // transcript for `pi_ai::utils::deferred_tools` callers.
            for block in &msg.content {
                let Content::ToolResult(result) = block else {
                    continue;
                };
                let call_id = result
                    .tool_call_id
                    .split_once('|')
                    .map(|(call_id, _)| call_id)
                    .unwrap_or(&result.tool_call_id);
                let mut output = match &*result.content {
                    Content::Text(t) => t.text.clone(),
                    Content::Image(_) => result
                        .details
                        .as_ref()
                        .and_then(|d| d.get("image_text"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    other => serde_json::to_string(other).unwrap_or_default(),
                };
                let mut images: Vec<&pi_protocol::ImageContent> = Vec::new();
                if let Content::Image(image) = &*result.content {
                    images.push(image);
                }
                images.extend(result.images.iter());
                let output_value = if images.is_empty() {
                    if output.is_empty() {
                        output = "(no tool output)".to_string();
                    }
                    Value::String(output)
                } else {
                    let mut parts = Vec::new();
                    if !output.is_empty() {
                        parts.push(serde_json::json!({"type": "input_text", "text": output}));
                    }
                    for image in images {
                        parts.push(serde_json::json!({
                            "type": "input_image",
                            "detail": "auto",
                            "image_url": format!("data:{};base64,{}", image.mime_type, image.data),
                        }));
                    }
                    Value::Array(parts)
                };
                input.push(serde_json::json!({
                    "type": "function_call_output",
                    "call_id": call_id,
                    "output": output_value,
                }));
            }
            Ok(())
        }
    }
}

/// Concatenate the bare text blocks of a message.
pub(crate) fn join_text(msg: &Message) -> String {
    msg.content
        .iter()
        .filter_map(|c| match c {
            Content::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

// ---------------------------------------------------------------------------
// Wire types — request
// ---------------------------------------------------------------------------

/// Responses request body.
#[derive(Debug, Clone, Serialize)]
pub struct ResponsesRequest {
    /// Model identifier (`gpt-5`, `o4-mini`, …).
    pub model: String,
    /// Conversation items, in order (instruction / user messages,
    /// replayed reasoning items, assistant `message` items,
    /// `function_call` and `function_call_output` items).
    pub input: Vec<Value>,
    /// Flat tool descriptors. Skipped when empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<ResponsesTool>>,
    /// Whether the server should stream events.
    pub stream: bool,
    /// Always `false`: pi keeps conversation state client-side.
    pub store: bool,
    /// Sampling temperature.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Output-token cap (never below [`MIN_OUTPUT_TOKENS`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    /// Prompt-cache routing key (the session id).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
    /// `24h` for long retention.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_retention: Option<String>,
    /// Explicit prompt-cache options for models that take them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_options: Option<Value>,
    /// `{effort, summary}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<Value>,
    /// `["reasoning.encrypted_content"]` so reasoning can be replayed with
    /// `store: false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
    /// `auto` / `none`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<String>,
}

/// Flat tool descriptor (Responses does not nest it like Chat Completions).
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponsesTool {
    /// A function tool.
    Function {
        /// Tool name.
        name: String,
        /// Human-readable description.
        description: String,
        /// JSON Schema for the arguments object.
        parameters: Value,
    },
}

// ---------------------------------------------------------------------------
// Wire types — non-streaming response
// ---------------------------------------------------------------------------

/// Non-streaming `/responses` response body (only the fields pi consumes).
#[derive(Debug, Clone, Deserialize)]
pub struct ResponsesResponse {
    /// Model that produced the response.
    #[serde(default)]
    pub model: String,
    /// `completed` | `incomplete` | `failed` | …
    #[serde(default)]
    pub status: Option<String>,
    /// Output items in order.
    #[serde(default)]
    pub output: Vec<ResponsesOutputItem>,
    /// Token usage.
    #[serde(default)]
    pub usage: Option<ResponsesUsage>,
    /// Present when `status == "incomplete"`.
    #[serde(default)]
    pub incomplete_details: Option<ResponsesIncompleteDetails>,
    /// Present when `status == "failed"`.
    #[serde(default)]
    pub error: Option<ResponsesErrorBody>,
}

/// One output item.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponsesOutputItem {
    /// An assistant message.
    Message {
        /// Content parts.
        #[serde(default)]
        content: Vec<ResponsesOutputContent>,
    },
    /// A reasoning item (metadata only; not stored in `Content`).
    Reasoning {
        /// Summary parts.
        #[serde(default)]
        summary: Vec<ResponsesSummaryPart>,
    },
    /// A tool call.
    FunctionCall {
        /// `fc_…` item id.
        #[serde(default)]
        id: Option<String>,
        /// Provider call identifier.
        #[serde(default)]
        call_id: Option<String>,
        /// Tool name.
        #[serde(default)]
        name: Option<String>,
        /// JSON-encoded arguments.
        #[serde(default)]
        arguments: String,
    },
    /// Any item this port does not model (image, web search, …).
    #[serde(other)]
    Other,
}

/// One content part of an output message.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponsesOutputContent {
    /// Assistant text.
    OutputText {
        /// The text.
        #[serde(default)]
        text: String,
    },
    /// A refusal.
    Refusal {
        /// The refusal text.
        #[serde(default)]
        refusal: String,
    },
    /// Unmodelled part.
    #[serde(other)]
    Other,
}

/// One reasoning-summary part.
#[derive(Debug, Clone, Deserialize)]
pub struct ResponsesSummaryPart {
    /// Summary text.
    #[serde(default)]
    pub text: String,
}

/// Token usage as reported by the Responses endpoint.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ResponsesUsage {
    /// Prompt tokens.
    #[serde(default)]
    pub input_tokens: u32,
    /// Generated tokens (includes reasoning tokens).
    #[serde(default)]
    pub output_tokens: u32,
    /// Total tokens.
    #[serde(default)]
    pub total_tokens: u32,
    /// Breakdown details.
    #[serde(default)]
    pub input_tokens_details: Option<ResponsesInputTokensDetails>,
    /// Reasoning / thinking breakdown (`output_tokens_details.reasoning_tokens`).
    #[serde(default)]
    pub output_tokens_details: Option<ResponsesOutputTokensDetails>,
}

/// Reasoning breakdown of [`ResponsesUsage`]. Already counted in
/// `output_tokens`; `None` when the server does not report one.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ResponsesOutputTokensDetails {
    /// Tokens spent reasoning.
    #[serde(default)]
    pub reasoning_tokens: u32,
}

/// Cached-token breakdown of [`ResponsesUsage`].
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ResponsesInputTokensDetails {
    /// Input tokens served from the prompt cache.
    #[serde(default)]
    pub cached_tokens: u32,
    /// Input tokens written into the prompt cache (OpenRouter-compatible).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u32>,
}

/// Why a response was truncated.
#[derive(Debug, Clone, Deserialize)]
pub struct ResponsesIncompleteDetails {
    /// e.g. `max_output_tokens`.
    #[serde(default)]
    pub reason: Option<String>,
}

/// Failure body of a response (or of an `error` stream event).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ResponsesErrorBody {
    /// Error message.
    #[serde(default)]
    pub message: Option<String>,
}

impl ResponsesUsage {
    /// Fold the wire shape into the protocol [`Usage`].
    ///
    /// `cached_tokens` maps to [`Usage::cache_read`]; `total` is taken
    /// from the wire when present, otherwise derived.
    fn into_usage(self) -> Usage {
        let details = self.input_tokens_details.as_ref();
        let cache_read = details.map(|d| d.cached_tokens).unwrap_or_default();
        let cache_write = details
            .and_then(|d| d.cache_write_tokens)
            .unwrap_or_default();
        // OpenAI counts cached and cache-write tokens inside `input_tokens`,
        // so they must be separated out or the input count double-counts
        // against the context window. Mirrors the TypeScript port
        // (`packages/ai/src/api/openai-responses-shared.ts:566-572`).
        let input = self
            .input_tokens
            .saturating_sub(cache_read)
            .saturating_sub(cache_write);
        let total = if self.total_tokens == 0 {
            input
                .saturating_add(self.output_tokens)
                .saturating_add(cache_read)
                .saturating_add(cache_write)
        } else {
            self.total_tokens
        };
        Usage {
            input,
            output: self.output_tokens,
            cache_read,
            cache_write,
            cache_write_1h: None,
            reasoning: self
                .output_tokens_details
                .as_ref()
                .map(|details| details.reasoning_tokens),
            // Filled in by the agent loop; see `openai.rs`.
            cost: pi_protocol::UsageCost::default(),
            total,
        }
    }
}

/// Map an `incomplete_details.reason` to a stop reason.
fn stop_reason_from_incomplete(reason: Option<&str>) -> StopReason {
    match reason {
        Some("max_output_tokens") => StopReason::MaxTokens,
        Some("content_filter") => StopReason::Error,
        _ => StopReason::Stop,
    }
}

impl ResponsesResponse {
    /// Convert into the final [`AssistantMessage`].
    fn into_assistant_message(self, fallback_model: &str) -> Result<AssistantMessage, StreamError> {
        if self.status.as_deref() == Some("failed") {
            let message = self
                .error
                .and_then(|e| e.message)
                .unwrap_or_else(|| "OpenAI returned a failed response".to_string());
            return Err(StreamError::Malformed(format!(
                "OpenAI Responses error: {message}"
            )));
        }
        let mut content = Vec::new();
        let mut saw_tool_call = false;
        for item in self.output {
            match item {
                ResponsesOutputItem::Message { content: parts } => {
                    let text: String = parts
                        .iter()
                        .map(|p| match p {
                            ResponsesOutputContent::OutputText { text } => text.clone(),
                            ResponsesOutputContent::Refusal { refusal } => refusal.clone(),
                            ResponsesOutputContent::Other => String::new(),
                        })
                        .collect();
                    if !text.is_empty() {
                        content.push(Content::Text(TextContent { text }));
                    }
                }
                ResponsesOutputItem::FunctionCall {
                    id,
                    call_id,
                    name,
                    arguments,
                } => {
                    saw_tool_call = true;
                    content.push(Content::ToolCall(ToolCall {
                        id: compose_tool_call_id(call_id.as_deref(), id.as_deref()),
                        name: name.unwrap_or_default(),
                        arguments: parse_arguments(&arguments),
                    }));
                }
                ResponsesOutputItem::Reasoning { .. } | ResponsesOutputItem::Other => {}
            }
        }
        let stop_reason = match self.status.as_deref() {
            Some("incomplete") => stop_reason_from_incomplete(
                self.incomplete_details
                    .as_ref()
                    .and_then(|d| d.reason.as_deref()),
            ),
            _ if saw_tool_call => StopReason::ToolUse,
            _ => StopReason::Stop,
        };
        let usage = self
            .usage
            .map(ResponsesUsage::into_usage)
            .unwrap_or_default();
        Ok(AssistantMessage {
            model: if self.model.is_empty() {
                fallback_model.to_string()
            } else {
                self.model
            },
            content,
            stop_reason,
            usage,
            error_message: None,
        })
    }
}

/// Parse an accumulated arguments string, tolerating partial or malformed JSON.
fn parse_arguments(arguments: &str) -> Value {
    parse_streaming_json(Some(arguments))
}

// ---------------------------------------------------------------------------
// SSE parser
// ---------------------------------------------------------------------------

/// Parse an OpenAI Responses SSE byte stream into an
/// [`AssistantMessageEventStream`].
///
/// Each frame is one JSON object carrying its own `type`:
///
/// ```text
/// event: response.output_text.delta
/// data: {"type":"response.output_text.delta","output_index":0,"delta":"hi"}
/// ```
///
/// Lines that don't start with `data:` are ignored, as is the
/// `data: [DONE]` sentinel. Malformed JSON surfaces as
/// [`StreamError::Malformed`].
pub fn parse_sse(
    bytes: impl futures::Stream<Item = Result<Bytes, StreamError>> + Send + 'static,
    model_id: String,
) -> AssistantMessageEventStream {
    Box::pin(ResponsesSseStream::new(bytes, model_id))
}

/// In-flight tool call assembled from streaming deltas.
#[derive(Debug, Clone, Default)]
struct PendingToolCall {
    call_id: Option<String>,
    /// The `fc_…` item id, kept so a replay can pair the call with its
    /// reasoning item.
    item_id: Option<String>,
    name: Option<String>,
    /// Arguments fragment, accumulated verbatim.
    arguments: String,
}

/// Accumulated output, keyed by `output_index` so the final `Done`
/// content can be materialised in provider order regardless of arrival
/// order. Text and tool calls live in separate maps because one
/// `output_index` names exactly one output item: a text delta that
/// arrives for an index already holding a tool call (a protocol
/// violation) then costs nothing and drops neither block.
#[derive(Default)]
struct ParserState {
    /// Text blocks by `output_index`.
    text_blocks: BTreeMap<u32, String>,
    /// In-flight tool calls by `output_index`.
    tool_calls: BTreeMap<u32, PendingToolCall>,
    /// Reasoning items by `output_index`: the streamed summary text and,
    /// once `output_item.done` arrives, the full item (encrypted content
    /// included) that becomes the thinking block's signature.
    thinking: BTreeMap<u32, PendingReasoning>,
    /// Token usage from the terminal event.
    usage: Usage,
    /// Stop reason set by the terminal event.
    stop_reason: Option<StopReason>,
}

impl ParserState {
    fn text_slot(&mut self, index: u32) -> &mut String {
        self.text_blocks.entry(index).or_default()
    }

    fn tool_slot(&mut self, index: u32) -> &mut PendingToolCall {
        self.tool_calls.entry(index).or_default()
    }

    fn thinking_slot(&mut self, index: u32) -> &mut PendingReasoning {
        self.thinking.entry(index).or_default()
    }

    /// Materialise the accumulated blocks into `Done` content.
    fn content(&self) -> Vec<Content> {
        let mut content = Vec::with_capacity(self.text_blocks.len() + self.tool_calls.len());
        let mut indices: Vec<u32> = self
            .text_blocks
            .keys()
            .chain(self.thinking.keys())
            .chain(self.tool_calls.keys())
            .copied()
            .collect();
        indices.sort_unstable();
        indices.dedup();
        for index in indices {
            if let Some(reasoning) = self.thinking.get(&index) {
                if !reasoning.text.is_empty() || reasoning.item.is_some() {
                    content.push(Content::Thinking(pi_protocol::ThinkingContent {
                        thinking: reasoning.text.clone(),
                        signature: reasoning.item.as_ref().map(Value::to_string),
                        redacted: false,
                    }));
                }
            }
            if let Some(text) = self.text_blocks.get(&index) {
                if !text.is_empty() {
                    content.push(Content::Text(TextContent { text: text.clone() }));
                }
            }
            if let Some(call) = self.tool_calls.get(&index) {
                content.push(Content::ToolCall(ToolCall {
                    id: compose_tool_call_id(call.call_id.as_deref(), call.item_id.as_deref()),
                    name: call.name.clone().unwrap_or_default(),
                    arguments: parse_arguments(&call.arguments),
                }));
            }
        }
        content
    }

    fn has_tool_call(&self) -> bool {
        !self.tool_calls.is_empty()
    }
}

/// One reasoning output item in flight.
#[derive(Debug, Clone, Default)]
struct PendingReasoning {
    /// Summary / reasoning text streamed so far.
    text: String,
    /// The complete reasoning item from `output_item.done`.
    item: Option<Value>,
}

/// Upstream's tool-call id: `call_id|item_id`, so a replay can echo the
/// `fc_…` item id next to the call id (`openai-responses-shared.ts`).
fn compose_tool_call_id(call_id: Option<&str>, item_id: Option<&str>) -> String {
    match (call_id, item_id) {
        (Some(call_id), Some(item_id)) if !item_id.is_empty() => format!("{call_id}|{item_id}"),
        (Some(call_id), _) => call_id.to_string(),
        (None, Some(item_id)) => item_id.to_string(),
        (None, None) => String::new(),
    }
}

/// Reasoning text of a completed reasoning item: the summary, else the raw
/// reasoning content (upstream `output_item.done` handling).
fn reasoning_item_text(item: &Value) -> String {
    let join = |key: &str| -> String {
        item.get(key)
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n\n")
            })
            .unwrap_or_default()
    };
    let summary = join("summary");
    if summary.is_empty() {
        join("content")
    } else {
        summary
    }
}

struct ResponsesSseStream {
    inner: std::pin::Pin<Box<dyn futures::Stream<Item = Result<Bytes, StreamError>> + Send>>,
    /// Half-parsed SSE buffer (bytes from the most recent chunk).
    line_buffer: Vec<u8>,
    /// Currently buffered `data:` lines for the in-flight event.
    data_lines: Vec<String>,
    /// Pending events produced by the current chunk but not yet yielded.
    pending: std::collections::VecDeque<Result<AssistantMessageEvent, StreamError>>,
    /// True once the stream sent its final `Done`.
    finished: bool,
    /// True once we've emitted the initial `Start`.
    started: bool,
    model_id: String,
    state: ParserState,
}

impl ResponsesSseStream {
    fn new(
        bytes: impl futures::Stream<Item = Result<Bytes, StreamError>> + Send + 'static,
        model_id: String,
    ) -> Self {
        Self {
            inner: Box::pin(bytes),
            line_buffer: Vec::new(),
            data_lines: Vec::new(),
            pending: std::collections::VecDeque::new(),
            finished: false,
            started: false,
            model_id,
            state: ParserState::default(),
        }
    }

    fn feed(&mut self, bytes: &Bytes) -> Result<(), StreamError> {
        self.line_buffer.extend_from_slice(bytes);
        while let Some(rel_end) = find_newline(&self.line_buffer) {
            let raw = self.line_buffer.drain(..rel_end).collect::<Vec<_>>();
            if !self.line_buffer.is_empty() {
                self.line_buffer.remove(0);
            }
            self.process_line(&raw)?;
        }
        Ok(())
    }

    fn process_line(&mut self, raw: &[u8]) -> Result<(), StreamError> {
        let line = if raw.starts_with(b"\xEF\xBB\xBF") {
            &raw[3..]
        } else {
            raw
        };
        if line.is_empty() {
            return self.dispatch_event();
        }
        if line.first() == Some(&b':') {
            return Ok(());
        }
        let (field, value) = match split_field(line) {
            Some(parts) => parts,
            None => return Ok(()),
        };
        if field == b"data" {
            self.data_lines
                .push(String::from_utf8_lossy(value).into_owned());
        }
        // `event:` / `id:` / `retry:` carry no information we need: the
        // JSON payload's `type` field is authoritative.
        Ok(())
    }

    fn dispatch_event(&mut self) -> Result<(), StreamError> {
        if self.data_lines.is_empty() {
            return Ok(());
        }
        let payload = self.data_lines.join("\n");
        self.data_lines.clear();
        if payload.trim() == "[DONE]" {
            return Ok(());
        }
        self.handle_event(&payload)
    }

    fn handle_event(&mut self, data: &str) -> Result<(), StreamError> {
        let event: StreamEvent = serde_json::from_str(data)
            .map_err(|e| StreamError::Malformed(format!("Responses SSE JSON: {e}: {data}")))?;
        // Copy the discriminator out so the arms below can move `event`.
        let kind = event.kind.clone();

        if !self.started {
            self.started = true;
            self.pending.push_back(Ok(AssistantMessageEvent::Start {
                model: self.model_id.clone(),
            }));
        }

        match kind.as_str() {
            "response.created" | "response.in_progress" | "response.queued" => {}
            "response.output_item.added" => self.handle_item_added(event),
            "response.output_item.done" => self.handle_item_done(event)?,
            "response.output_text.delta" => {
                if let Some(delta) = event.delta.as_deref().filter(|d| !d.is_empty()) {
                    let index = event.output_index.unwrap_or_default();
                    self.state.text_slot(index).push_str(delta);
                    self.pending.push_back(Ok(AssistantMessageEvent::TextDelta {
                        delta: delta.to_string(),
                    }));
                }
            }
            // A refusal is assistant-visible text; the protocol has no
            // separate variant for it.
            "response.refusal.delta" => {
                if let Some(delta) = event.delta.as_deref().filter(|d| !d.is_empty()) {
                    let index = event.output_index.unwrap_or_default();
                    self.state.text_slot(index).push_str(delta);
                    self.pending.push_back(Ok(AssistantMessageEvent::TextDelta {
                        delta: delta.to_string(),
                    }));
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(delta) = event.delta.as_deref().filter(|d| !d.is_empty()) {
                    self.state
                        .thinking_slot(event.output_index.unwrap_or_default())
                        .text
                        .push_str(delta);
                    self.pending
                        .push_back(Ok(AssistantMessageEvent::ThinkingDelta {
                            delta: delta.to_string(),
                        }));
                }
            }
            // Upstream separates summary parts with a blank line.
            "response.reasoning_summary_part.done" => {
                let slot = self
                    .state
                    .thinking_slot(event.output_index.unwrap_or_default());
                if !slot.text.is_empty() {
                    slot.text.push_str("\n\n");
                    self.pending
                        .push_back(Ok(AssistantMessageEvent::ThinkingDelta {
                            delta: "\n\n".to_string(),
                        }));
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(delta) = event.delta.as_deref().filter(|d| !d.is_empty()) {
                    let index = event.output_index.unwrap_or_default();
                    self.state.tool_slot(index).arguments.push_str(delta);
                    self.pending
                        .push_back(Ok(AssistantMessageEvent::ToolCallDelta {
                            index,
                            id: None,
                            name: None,
                            arguments_delta: Some(delta.to_string()),
                        }));
                }
            }
            // The `…arguments.done` event repeats the full argument
            // string; treat it as authoritative so a server that only
            // sends `done` (no deltas) still yields complete arguments.
            "response.function_call_arguments.done" => {
                if let Some(arguments) = event.arguments.as_deref() {
                    let index = event.output_index.unwrap_or_default();
                    self.state.tool_slot(index).arguments = arguments.to_string();
                }
            }
            // `response.done` is the ChatGPT (Codex) backend's spelling of
            // `response.completed`.
            "response.completed" | "response.done" => self.handle_terminal(event, false),
            "response.incomplete" => self.handle_terminal(event, true),
            "response.failed" => {
                let message = event
                    .response
                    .as_ref()
                    .and_then(|r| r.error.as_ref())
                    .and_then(|e| e.message.clone())
                    .or_else(|| event.message.clone())
                    .unwrap_or_else(|| "OpenAI returned a failed response".to_string());
                self.pending.push_back(Err(StreamError::Malformed(format!(
                    "OpenAI Responses error: {message}"
                ))));
                // Terminal: do not synthesise a `Done` after the failure.
                self.finished = true;
            }
            "error" => {
                let message = event
                    .message
                    .clone()
                    .or_else(|| event.error.as_ref().and_then(|e| e.message.clone()))
                    .unwrap_or_else(|| "OpenAI returned an error event".to_string());
                self.pending.push_back(Err(StreamError::Malformed(format!(
                    "OpenAI Responses error: {message}"
                ))));
                self.finished = true;
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_item_added(&mut self, event: StreamEvent) {
        let index = event.output_index.unwrap_or_default();
        let Some(item) = event
            .item
            .and_then(|raw| serde_json::from_value::<StreamItem>(raw).ok())
        else {
            return;
        };
        match item.kind.as_str() {
            "function_call" => {
                let arguments = item.arguments.unwrap_or_default();
                let slot = self.state.tool_slot(index);
                if let Some(id) = item.call_id.as_ref().or(item.id.as_ref()) {
                    slot.call_id = Some(id.clone());
                }
                if item.call_id.is_some() {
                    slot.item_id = item.id.clone();
                }
                if let Some(name) = item.name.as_ref() {
                    slot.name = Some(name.clone());
                }
                if !arguments.is_empty() {
                    slot.arguments.push_str(&arguments);
                }
                let id = slot.call_id.as_ref().map(|_| {
                    compose_tool_call_id(slot.call_id.as_deref(), slot.item_id.as_deref())
                });
                self.pending
                    .push_back(Ok(AssistantMessageEvent::ToolCallDelta {
                        index,
                        id,
                        name: slot.name.clone(),
                        arguments_delta: if arguments.is_empty() {
                            None
                        } else {
                            Some(arguments)
                        },
                    }));
            }
            "message" => {
                let _ = self.state.text_slot(index);
            }
            "reasoning" => {
                let _ = self.state.thinking_slot(index);
            }
            _ => {}
        }
    }

    fn handle_item_done(&mut self, event: StreamEvent) -> Result<(), StreamError> {
        let index = event.output_index.unwrap_or_default();
        let Some(raw) = event.item else {
            return Ok(());
        };
        let Ok(item) = serde_json::from_value::<StreamItem>(raw.clone()) else {
            return Ok(());
        };
        match item.kind.as_str() {
            "function_call" => {
                let slot = self.state.tool_slot(index);
                if let Some(id) = item.call_id.as_ref().or(item.id.as_ref()) {
                    slot.call_id = Some(id.clone());
                }
                if item.call_id.is_some() && item.id.is_some() {
                    slot.item_id = item.id.clone();
                }
                if let Some(name) = item.name.as_ref() {
                    slot.name = Some(name.clone());
                }
                if let Some(arguments) = item.arguments.as_ref() {
                    slot.arguments = arguments.clone();
                }
            }
            "message" => {
                let text: String = item
                    .content
                    .unwrap_or_default()
                    .iter()
                    .map(|part| match part {
                        ResponsesOutputContent::OutputText { text } => text.clone(),
                        ResponsesOutputContent::Refusal { refusal } => refusal.clone(),
                        ResponsesOutputContent::Other => String::new(),
                    })
                    .collect();
                if !text.is_empty() {
                    let slot = self.state.text_slot(index);
                    slot.clear();
                    slot.push_str(&text);
                }
            }
            "reasoning" => {
                let text = reasoning_item_text(&raw);
                let slot = self.state.thinking_slot(index);
                if !text.is_empty() {
                    slot.text = text;
                }
                slot.item = Some(raw);
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_terminal(&mut self, event: StreamEvent, incomplete: bool) {
        let response = event.response;
        if let Some(usage) = response.as_ref().and_then(|r| r.usage.clone()) {
            self.state.usage = usage.into_usage();
        }
        let reason = response
            .as_ref()
            .and_then(|r| r.incomplete_details.as_ref())
            .and_then(|d| d.reason.as_deref());
        self.state.stop_reason = Some(if incomplete {
            stop_reason_from_incomplete(reason)
        } else if self.state.has_tool_call() {
            StopReason::ToolUse
        } else {
            StopReason::Stop
        });
    }

    fn finalize(&mut self) {
        let stop_reason = self
            .state
            .stop_reason
            .unwrap_or(if self.state.has_tool_call() {
                StopReason::ToolUse
            } else {
                StopReason::Stop
            });
        let content = self.state.content();
        let usage = self.state.usage;
        self.pending.push_back(Ok(AssistantMessageEvent::Done {
            content,
            stop_reason,
            usage,
        }));
    }
}

impl futures::Stream for ResponsesSseStream {
    type Item = Result<AssistantMessageEvent, StreamError>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        if let Some(ev) = self.pending.pop_front() {
            return std::task::Poll::Ready(Some(ev));
        }
        if self.finished {
            return std::task::Poll::Ready(None);
        }
        loop {
            match self.inner.as_mut().poll_next(cx) {
                std::task::Poll::Pending => return std::task::Poll::Pending,
                std::task::Poll::Ready(None) => {
                    self.finished = true;
                    if !self.line_buffer.is_empty() {
                        let buf = std::mem::take(&mut self.line_buffer);
                        if let Err(e) = self.process_line(&buf) {
                            return std::task::Poll::Ready(Some(Err(e)));
                        }
                    }
                    self.dispatch_event()?;
                    self.finalize();
                    if let Some(ev) = self.pending.pop_front() {
                        return std::task::Poll::Ready(Some(ev));
                    }
                    return std::task::Poll::Ready(None);
                }
                std::task::Poll::Ready(Some(Err(e))) => {
                    self.finished = true;
                    return std::task::Poll::Ready(Some(Err(e)));
                }
                std::task::Poll::Ready(Some(Ok(chunk))) => {
                    if let Err(e) = self.feed(&chunk) {
                        self.finished = true;
                        return std::task::Poll::Ready(Some(Err(e)));
                    }
                    if let Some(ev) = self.pending.pop_front() {
                        return std::task::Poll::Ready(Some(ev));
                    }
                }
            }
        }
    }
}

fn find_newline(buf: &[u8]) -> Option<usize> {
    for (i, b) in buf.iter().enumerate() {
        if *b == b'\n' || *b == b'\r' {
            return Some(i);
        }
    }
    None
}

fn split_field(line: &[u8]) -> Option<(&[u8], &[u8])> {
    let idx = line.iter().position(|b| *b == b':')?;
    let field = &line[..idx];
    let mut value = &line[idx + 1..];
    if value.first() == Some(&b' ') {
        value = &value[1..];
    }
    Some((field, value))
}

/// One SSE frame, flattened: the fields used by every event type live on
/// one struct so dispatch stays a single `match` on `kind` instead of a
/// per-event deserializer.
#[derive(Debug, Default, Deserialize)]
struct StreamEvent {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    output_index: Option<u32>,
    #[serde(default)]
    delta: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    error: Option<ResponsesErrorBody>,
    /// Raw `item` object; parsed into [`StreamItem`] on demand, and kept
    /// whole for reasoning items (their replay signature).
    #[serde(default)]
    item: Option<Value>,
    #[serde(default)]
    response: Option<StreamResponse>,
}

/// The `item` object of `response.output_item.added` / `.done`.
#[derive(Debug, Default, Deserialize)]
struct StreamItem {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    call_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
    #[serde(default)]
    content: Option<Vec<ResponsesOutputContent>>,
}

/// The `response` object of the terminal events.
#[derive(Debug, Default, Deserialize)]
struct StreamResponse {
    #[serde(default)]
    usage: Option<ResponsesUsage>,
    #[serde(default)]
    incomplete_details: Option<ResponsesIncompleteDetails>,
    #[serde(default)]
    error: Option<ResponsesErrorBody>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{stream, StreamExt};
    use pi_protocol::{Api, ProviderId, ToolDefinition};
    use serde_json::json;

    fn model() -> Model {
        Model {
            provider: ProviderId::new("openai"),
            id: "gpt-5".into(),
            api: Api::OpenAiResponses,
            label: None,
            context_window: 400_000,
            max_output_tokens: 128_000,
        }
    }

    fn ctx() -> Context {
        let mut ctx = Context::new("you are pi");
        ctx.messages.push(Message {
            role: Role::User,
            content: vec![Content::text("what's the weather in SF?")],
            model: None,
        });
        ctx.tools.push(ToolDefinition {
            name: "get_weather".into(),
            label: "Get weather".into(),
            description: "Get the current weather for a city".into(),
            parameters: json!({
                "type": "object",
                "properties": {"city": {"type": "string"}},
                "required": ["city"],
            }),
            metadata: None,
        });
        ctx
    }

    fn replay(fixture: &str) -> Vec<Result<AssistantMessageEvent, StreamError>> {
        let bytes = fixture.as_bytes().to_vec();
        let chunks: Vec<Result<Bytes, StreamError>> = bytes
            .chunks(7)
            .map(|c| Ok(Bytes::copy_from_slice(c)))
            .collect();
        let s = parse_sse(Box::pin(stream::iter(chunks)), "gpt-5".into());
        futures::executor::block_on(s.collect::<Vec<_>>())
    }

    fn done(
        events: &[Result<AssistantMessageEvent, StreamError>],
    ) -> (Vec<Content>, StopReason, Usage) {
        match events.last() {
            Some(Ok(AssistantMessageEvent::Done {
                content,
                stop_reason,
                usage,
            })) => (content.clone(), *stop_reason, *usage),
            other => panic!("expected trailing Done, got {other:?}"),
        }
    }

    #[test]
    fn request_uses_the_responses_wire_shape() {
        let req = OpenAiResponsesProvider::build_request(
            &model(),
            &ctx(),
            &SimpleStreamOptions::default(),
            true,
        )
        .expect("build request");
        let v = serde_json::to_value(&req).expect("serialize");
        assert_eq!(v["model"], "gpt-5");
        assert_eq!(v["stream"], true);
        assert_eq!(v["store"], false);
        // The system prompt is a leading role item (no `type`, upstream
        // `convertResponsesMessages`); a reasoning model gets the
        // `developer` role.
        assert!(v["input"][0].get("type").is_none());
        assert_eq!(v["input"][0]["role"], "developer");
        assert_eq!(v["input"][0]["content"], "you are pi");
        assert_eq!(v["input"][1]["role"], "user");
        // Tools are flat (no nested `function` object like Chat Completions).
        assert_eq!(v["tools"][0]["type"], "function");
        assert_eq!(v["tools"][0]["name"], "get_weather");
        assert!(v["tools"][0].get("function").is_none());
        assert!(v.get("messages").is_none());
    }

    #[test]
    fn max_output_tokens_is_clamped_to_the_endpoint_minimum() {
        let options = SimpleStreamOptions {
            max_tokens: Some(4),
            ..Default::default()
        };
        let req = OpenAiResponsesProvider::build_request(&model(), &ctx(), &options, false)
            .expect("build request");
        assert_eq!(req.max_output_tokens, Some(MIN_OUTPUT_TOKENS));
        // A larger value passes through untouched.
        let options = SimpleStreamOptions {
            max_tokens: Some(1024),
            ..Default::default()
        };
        let req = OpenAiResponsesProvider::build_request(&model(), &ctx(), &options, false)
            .expect("build request");
        assert_eq!(req.max_output_tokens, Some(1024));
    }

    #[test]
    fn tool_history_round_trips_as_function_call_items() {
        let mut ctx = ctx();
        ctx.messages.push(Message {
            role: Role::Assistant,
            content: vec![
                Content::text("checking"),
                Content::ToolCall(ToolCall {
                    id: "call_abc".into(),
                    name: "get_weather".into(),
                    arguments: json!({"city": "SF"}),
                }),
            ],
            model: None,
        });
        ctx.messages.push(Message {
            role: Role::Tool,
            content: vec![Content::ToolResult(pi_protocol::ToolResult {
                tool_call_id: "call_abc".into(),
                content: Box::new(Content::text("72F and sunny")),
                is_error: false,
                details: None,
                added_tool_names: None,
                images: Vec::new(),
            })],
            model: None,
        });
        let req = OpenAiResponsesProvider::build_request(
            &model(),
            &ctx,
            &SimpleStreamOptions::default(),
            true,
        )
        .expect("build request");
        let v = serde_json::to_value(&req).expect("serialize");
        let items = v["input"].as_array().expect("input array");
        let call = items
            .iter()
            .find(|i| i["type"] == "function_call")
            .expect("a function_call item");
        assert_eq!(call["call_id"], "call_abc");
        assert_eq!(call["name"], "get_weather");
        assert_eq!(call["arguments"], "{\"city\":\"SF\"}");
        let result = items
            .iter()
            .find(|i| i["type"] == "function_call_output")
            .expect("a function_call_output item");
        assert_eq!(result["call_id"], "call_abc");
        assert_eq!(
            result["output"], "72F and sunny",
            "the tool output must be serialized, not dropped"
        );
        // The assistant text still travels as its own message item.
        assert!(items.iter().any(|i| i["type"] == "message"
            && i["role"] == "assistant"
            && i["status"] == "completed"
            && i["content"][0]["type"] == "output_text"
            && i["content"][0]["text"] == "checking"));
    }

    #[test]
    fn text_stream_emits_start_text_done() {
        let fixture = "\
event: response.created
data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\"}}

event: response.output_item.added
data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"message\",\"id\":\"msg_1\",\"role\":\"assistant\",\"content\":[]}}

event: response.output_text.delta
data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"Hello\"}

event: response.output_text.delta
data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\" there\"}

event: response.completed
data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"model\":\"gpt-5\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":12,\"output_tokens\":3,\"total_tokens\":15,\"input_tokens_details\":{\"cached_tokens\":4}}}}

";
        let events = replay(fixture);
        assert_eq!(
            events[0].as_ref().unwrap(),
            &AssistantMessageEvent::Start {
                model: "gpt-5".into()
            }
        );
        let deltas: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                Ok(AssistantMessageEvent::TextDelta { delta }) => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["Hello", " there"]);
        let (content, stop_reason, usage) = done(&events);
        assert_eq!(content, vec![Content::text("Hello there")]);
        assert_eq!(stop_reason, StopReason::Stop);
        // `input_tokens` counts the cached reads, so the fold moves them out:
        // 12 - 4 cached = 8 fresh input tokens (`total_tokens` stays 15).
        assert_eq!(usage.input, 8);
        assert_eq!(usage.output, 3);
        assert_eq!(usage.cache_read, 4);
        assert_eq!(usage.cache_write, 0);
        assert_eq!(usage.total, 15);
    }

    /// A provider with no cache breakdown keeps its raw input count, and a
    /// separate write count comes out of `input` without touching `cache_read`.
    #[test]
    fn responses_usage_separates_cache_read_and_write_from_input() {
        let plain: ResponsesUsage = serde_json::from_value(json!({
            "input_tokens": 20,
            "output_tokens": 9,
            "total_tokens": 29
        }))
        .expect("plain shape");
        let usage = plain.into_usage();
        assert_eq!(usage.input, 20);
        assert_eq!(usage.cache_read, 0);
        assert_eq!(usage.cache_write, 0);

        let cached: ResponsesUsage = serde_json::from_value(json!({
            "input_tokens": 2000,
            "output_tokens": 10,
            "total_tokens": 2010,
            "input_tokens_details": {"cached_tokens": 1500, "cache_write_tokens": 400}
        }))
        .expect("cached shape");
        let usage = cached.into_usage();
        assert_eq!(usage.cache_read, 1500);
        assert_eq!(usage.cache_write, 400);
        assert_eq!(usage.input, 100, "cached reads and writes leave input");
        assert_eq!(usage.total, 2010);
    }

    #[test]
    fn tool_call_stream_assembles_arguments_from_deltas() {
        let fixture = "\
data: {\"type\":\"response.created\",\"response\":{\"model\":\"gpt-5\"}}

data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_1\",\"name\":\"get_weather\",\"arguments\":\"\"}}

data: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":0,\"item_id\":\"fc_1\",\"delta\":\"{\\\"city\\\"\"}

data: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":0,\"item_id\":\"fc_1\",\"delta\":\":\\\"SF\\\"}\"}

data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_1\",\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\\\"SF\\\"}\"}}

data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":20,\"output_tokens\":9,\"total_tokens\":29}}}

";
        let events = replay(fixture);
        let first_tool_delta = events
            .iter()
            .find_map(|e| match e {
                Ok(AssistantMessageEvent::ToolCallDelta {
                    index,
                    id,
                    name,
                    arguments_delta,
                }) => Some((*index, id.clone(), name.clone(), arguments_delta.clone())),
                _ => None,
            })
            .expect("a tool call delta");
        assert_eq!(
            first_tool_delta,
            (
                0,
                Some("call_1|fc_1".into()),
                Some("get_weather".into()),
                None
            )
        );
        let (content, stop_reason, usage) = done(&events);
        assert_eq!(
            content,
            vec![Content::ToolCall(ToolCall {
                id: "call_1|fc_1".into(),
                name: "get_weather".into(),
                arguments: json!({"city": "SF"}),
            })]
        );
        assert_eq!(
            stop_reason,
            StopReason::ToolUse,
            "a stream carrying tool calls must not report a plain stop"
        );
        assert_eq!(usage.total, 29);
    }

    #[test]
    fn reasoning_deltas_stream_and_are_stored_as_a_thinking_block() {
        let fixture = "\
data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"reasoning\",\"id\":\"rs_1\",\"summary\":[]}}

data: {\"type\":\"response.reasoning_summary_text.delta\",\"output_index\":0,\"delta\":\"thinking…\"}

data: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"type\":\"message\",\"role\":\"assistant\"}}

data: {\"type\":\"response.output_text.delta\",\"output_index\":1,\"delta\":\"42\"}

data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":5,\"output_tokens\":2,\"total_tokens\":7}}}

";
        let events = replay(fixture);
        assert!(events.iter().any(|e| matches!(
            e,
            Ok(AssistantMessageEvent::ThinkingDelta { delta }) if delta == "thinking…"
        )));
        // Upstream keeps the reasoning item as a thinking block (it is
        // replayed with the signature on the next request).
        let (content, stop_reason, _) = done(&events);
        assert_eq!(content.len(), 2, "{content:?}");
        assert!(matches!(
            &content[0],
            Content::Thinking(thinking) if thinking.thinking == "thinking…"
        ));
        assert_eq!(content[1], Content::text("42"));
        assert_eq!(stop_reason, StopReason::Stop);
    }

    #[test]
    fn incomplete_response_maps_max_output_tokens() {
        let fixture = "\
data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"partial\"}

data: {\"type\":\"response.incomplete\",\"response\":{\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":1,\"output_tokens\":9,\"total_tokens\":10}}}

";
        let events = replay(fixture);
        let (content, stop_reason, _) = done(&events);
        assert_eq!(content, vec![Content::text("partial")]);
        assert_eq!(stop_reason, StopReason::MaxTokens);
    }

    #[test]
    fn failed_response_surfaces_the_provider_message() {
        let fixture = "\
data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"server_error\",\"message\":\"upstream exploded\"}}}

";
        let events = replay(fixture);
        let last = events.last().expect("at least one event").as_ref();
        let message = last.expect_err("failure must be an error").to_string();
        assert!(message.contains("upstream exploded"), "{message}");
    }

    #[test]
    fn error_event_surfaces_its_message() {
        let fixture = "\
data: {\"type\":\"error\",\"code\":\"rate_limit_exceeded\",\"message\":\"slow down\"}

";
        let events = replay(fixture);
        let message = events
            .last()
            .expect("at least one event")
            .as_ref()
            .expect_err("error event must be an error")
            .to_string();
        assert!(message.contains("slow down"), "{message}");
    }

    #[test]
    fn done_sentinel_does_not_end_the_stream_early() {
        // Azure deployments append `data: [DONE]`; the `response.completed`
        // event is what carries usage and must still be consumed.
        let fixture = "\
data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"hi\"}

data: [DONE]

data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1,\"total_tokens\":2}}}

";
        let events = replay(fixture);
        let (content, _, usage) = done(&events);
        assert_eq!(content, vec![Content::text("hi")]);
        assert_eq!(usage.total, 2);
    }

    #[test]
    fn malformed_json_is_reported_as_malformed() {
        let fixture = "data: {not json}\n\n";
        let events = replay(fixture);
        let message = events
            .last()
            .expect("at least one event")
            .as_ref()
            .expect_err("malformed frame must fail")
            .to_string();
        assert!(message.contains("Responses SSE JSON"), "{message}");
    }

    #[test]
    fn provider_url_and_object_safety() {
        let provider = OpenAiResponsesProvider::new("test-key");
        assert_eq!(provider.base_url, DEFAULT_BASE_URL);
        assert_eq!(provider.api_key, "test-key");
        let custom = OpenAiResponsesProvider::with_base_url("k", "http://localhost:8080/v1/");
        assert_eq!(custom.base_url, "http://localhost:8080/v1/");
        let _shared: std::sync::Arc<dyn StreamFn> = std::sync::Arc::new(provider);
    }
}
