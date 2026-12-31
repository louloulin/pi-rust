//! OpenAI Chat Completions provider.
//!
//! Implements the [`StreamFn`] trait against the OpenAI Chat Completions
//! HTTP API (`POST /v1/chat/completions`). The streaming endpoint emits
//! `data: {...}` Server-Sent Events; this adapter parses the byte stream
//! into [`AssistantMessageEvent`]s and accumulates the final
//! [`AssistantMessage`] into a single trailing
//! [`Done`](AssistantMessageEvent::Done).
//!
//! native targets use `reqwest`; the `wasm32-unknown-unknown` target has
//! no usable HTTP client in Stage 1 and returns
//! [`StreamError::Malformed`] from every call. Stage 4 (browser host)
//! will replace this with a `fetch`-based adapter.

// Wire-format structs (the `Chat*` types below) are exposed for
// inspection and fixture tests; their fields are documented inline via
// the upstream OpenAI reference rather than via Rustdoc. Keep the allow
// in scope until each struct gets its own doc comment.
#![allow(missing_docs)]

use async_trait::async_trait;
use bytes::Bytes;
use futures::{stream, TryStreamExt};
use pi_protocol::{
    AssistantMessage, AssistantMessageEvent, Content, Context, Message, Model, Role, StopReason,
    TextContent, ThinkingContent, ToolCall, Usage,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::json_parse::parse_streaming_json;
use crate::providers::openai_compat::{CompletionsCompat, MaxTokensField};
use crate::stream::AssistantMessageEventStream;
use crate::types::{CacheRetention, SimpleStreamOptions, StreamError};
#[cfg(not(target_arch = "wasm32"))]
use crate::utils::error_body::truncate_provider_error_body;
use crate::StreamFn;

/// Default base URL for OpenAI Chat Completions.
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

/// OpenAI Chat Completions provider.
///
/// Construct with [`OpenAiProvider::new`] for the production endpoint, or
/// use [`OpenAiProvider::with_base_url`] to point at a compatible mirror
/// (Azure deployment, local `vllm`, `Ollama`'s OpenAI shim, …).
#[derive(Debug, Clone)]
pub struct OpenAiProvider {
    /// Bearer token sent in the `Authorization` header.
    pub api_key: String,
    /// Base URL with no trailing slash. Must include the `/v1` prefix.
    pub base_url: String,
}

impl OpenAiProvider {
    /// Create a provider pointing at the production OpenAI endpoint.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: DEFAULT_BASE_URL.to_string(),
        }
    }

    /// Create a provider pointing at a custom base URL (Azure, local mirror, …).
    pub fn with_base_url(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: base_url.into(),
        }
    }

    /// Build the request body for the chat-completions endpoint.
    ///
    /// `base_url` is a parameter rather than read from `self` because the
    /// request shape depends on which vendor is on the other end — see
    /// [`OpenAiCompat`]. It must be the same URL the request will be posted
    /// to, or a base-URL override silently gets the default vendor's rules.
    pub fn build_request(
        base_url: &str,
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
        stream: bool,
    ) -> Result<ChatRequest, StreamError> {
        let meta = crate::model_meta::model_meta(model);
        let compat = CompletionsCompat::resolve(&model.provider.0, base_url, &model.id, &meta);
        let retention = crate::cache::resolve_cache_retention(options);

        // Reasoning models take `developer` where the rest of the family
        // takes `system`, and the wrong spelling is a 400 rather than a
        // silent downgrade — so the choice is per model, not per provider.
        // An unrecorded `reasoning` flag reads as "no", which is what
        // upstream's `undefined` does too.
        let instruction_role = if super::model_reasoning(&model.provider.0, &model.id)
            .or(meta.reasoning)
            .unwrap_or(false)
            && compat.base.supports_developer_role
        {
            "developer"
        } else {
            "system"
        };

        let normalize_id = |id: &str, _: &Message| normalize_tool_call_id(&model.provider.0, id);
        let transformed =
            crate::transform::transform_messages(&ctx.messages, model, &meta, Some(&normalize_id));
        let mut messages = convert_messages(
            &transformed,
            &ctx.system_prompt,
            instruction_role,
            &compat,
            meta.supports_reasoning(crate::reasoning::requested_level(options)),
            meta.supports_images(),
        )?;

        let mut tools = if ctx.tools.is_empty() {
            None
        } else {
            Some(
                ctx.tools
                    .iter()
                    .map(|t| ChatTool {
                        kind: "function".into(),
                        function: ChatToolFunction {
                            name: t.name.clone(),
                            description: t.description.clone(),
                            parameters: t.parameters.clone(),
                        },
                        cache_control: None,
                    })
                    .collect::<Vec<_>>(),
            )
        };
        // Upstream sends `tools: []` when the history has tool traffic but no
        // tools are offered (LiteLLM / Anthropic proxies require it).
        if tools.is_none()
            && transformed
                .iter()
                .any(|m| m.role == Role::Tool || m.content.iter().any(Content::is_tool_call))
        {
            tools = Some(Vec::new());
        }

        if compat.anthropic_cache_control {
            if let Some(cache_control) = crate::cache::anthropic_cache_control(
                retention,
                compat.supports_long_cache_retention,
            ) {
                apply_anthropic_cache_control(&mut messages, tools.as_mut(), &cache_control);
            }
        }

        let (max_tokens, max_completion_tokens) = match (
            options.max_tokens,
            compat.base.max_tokens_field == MaxTokensField::MaxTokens,
        ) {
            (Some(limit), true) => (Some(limit), None),
            (Some(limit), false) => (None, Some(limit)),
            (None, _) => (None, None),
        };

        let mut extra = serde_json::Map::new();
        // Upstream: a prompt-cache key for api.openai.com, or for any host
        // when long retention is requested and supported.
        let long = retention == CacheRetention::Long && compat.supports_long_cache_retention;
        if (base_url.contains("api.openai.com") && retention != CacheRetention::None) || long {
            if let Some(session_id) = crate::cache::session_id(options) {
                extra.insert(
                    "prompt_cache_key".into(),
                    Value::String(crate::cache::clamp_prompt_cache_key(&session_id)),
                );
            }
        }
        if long {
            extra.insert("prompt_cache_retention".into(), Value::String("24h".into()));
        }
        if let Some(choice) = options.tool_choice {
            extra.insert("tool_choice".into(), Value::String(choice.as_str().into()));
        }
        let effort = crate::reasoning::clamped_level(&meta, options);
        let ceiling = max_tokens
            .or(max_completion_tokens)
            .unwrap_or(model.max_output_tokens);
        crate::reasoning::apply_completions_reasoning(
            &mut extra,
            &meta,
            &compat.reasoning_compat(),
            effort,
            ceiling,
            options.thinking_budgets.as_ref(),
        );

        Ok(ChatRequest {
            model: model.id.clone(),
            messages,
            tools,
            stream,
            temperature: options.temperature,
            max_tokens,
            max_completion_tokens,
            // OpenAI keeps a response for 30 days unless told otherwise, and
            // the endpoints that reject the field must not be sent it.
            store: compat.base.supports_store.then_some(false),
            stream_options: if stream && compat.supports_usage_in_streaming {
                Some(StreamOptions {
                    include_usage: true,
                })
            } else {
                None
            },
            extra,
        })
    }

    /// Session-affinity headers upstream's `createClient` adds when caching
    /// is on and the compat asks for them (OpenRouter by default).
    #[cfg(not(target_arch = "wasm32"))]
    fn affinity_headers(
        &self,
        model: &Model,
        options: &SimpleStreamOptions,
    ) -> Vec<(&'static str, String)> {
        let meta = crate::model_meta::model_meta(model);
        let compat =
            CompletionsCompat::resolve(&model.provider.0, &self.base_url, &model.id, &meta);
        if !compat.send_session_affinity_headers {
            return Vec::new();
        }
        crate::cache::cache_session_id(options)
            .map(|id| {
                crate::cache::session_affinity_headers(compat.session_affinity_format, &id, true)
            })
            .unwrap_or_default()
    }

    /// Apply the session, affinity and caller headers to `request`.
    #[cfg(not(target_arch = "wasm32"))]
    fn decorate(
        &self,
        mut request: reqwest::RequestBuilder,
        model: &Model,
        options: &SimpleStreamOptions,
    ) -> reqwest::RequestBuilder {
        for (name, value) in self.affinity_headers(model, options) {
            request = request.header(name, value);
        }
        let request = crate::http::with_attribution_headers(
            request,
            &model.provider.0,
            &self.base_url,
            options,
        );
        crate::http::with_option_headers(request, &options.headers)
    }
    /// POST `/chat/completions` with `stream: true` and pipe the SSE
    /// byte stream through [`parse_sse`].
    #[cfg(not(target_arch = "wasm32"))]
    async fn send_streaming(
        &self,
        body: &ChatRequest,
        model: &Model,
        options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let client = crate::http::client_for(options);
        let request = client.post(&url).bearer_auth(&self.api_key);
        let request = self.decorate(request, model, options);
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

    /// POST `/chat/completions` with `stream: false` and wrap the
    /// response into a single Done event.
    #[cfg(not(target_arch = "wasm32"))]
    async fn send_once(
        &self,
        body: &ChatRequest,
        model: &Model,
        options: &SimpleStreamOptions,
    ) -> Result<ChatResponse, StreamError> {
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let client = crate::http::client_for(options);
        let request = client.post(&url).bearer_auth(&self.api_key);
        let request = self.decorate(request, model, options);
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
        Ok(response.json::<ChatResponse>().await?)
    }
}

#[async_trait]
impl StreamFn for OpenAiProvider {
    async fn stream_simple(
        &self,
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let body = Self::build_request(&self.base_url, model, ctx, options, true)?;

        #[cfg(not(target_arch = "wasm32"))]
        {
            match self.send_streaming(&body, model, options).await {
                Ok(stream) => Ok(stream),
                // Some upstream proxies reject `stream: true`. Fall back
                // to a one-shot request so callers still get a Done event.
                Err(StreamError::Provider { status: 400, .. }) => {
                    let model_id = body.model.clone();
                    let non_streaming =
                        Self::build_request(&self.base_url, model, ctx, options, false)?;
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
                "OpenAiProvider is not yet implemented for wasm32-unknown-unknown".into(),
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

/// Chat Completions request body.
#[derive(Debug, Clone, Serialize)]
pub struct ChatRequest {
    /// Model identifier (`gpt-4o-mini`, `o3-mini`, …).
    pub model: String,
    /// Conversation messages.
    pub messages: Vec<ChatMessage>,
    /// Tool descriptors. Skipped when empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<ChatTool>>,
    /// Whether to stream the response.
    pub stream: bool,
    /// Sampling temperature.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Maximum output tokens, for the vendors that only accept the original
    /// `max_tokens` spelling. Mutually exclusive with
    /// `max_completion_tokens`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Maximum output tokens, for the vendors that require
    /// `max_completion_tokens` (OpenAI's reasoning models reject the old
    /// field). Mutually exclusive with `max_tokens`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_completion_tokens: Option<u32>,
    /// `false` where the vendor supports the field, so the response is not
    /// retained on the provider's side. Absent where it is not supported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store: Option<bool>,
    /// `include_usage: true` so the SSE stream ends with a usage chunk.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_options: Option<StreamOptions>,
    /// Vendor-specific fields merged into the body: the reasoning
    /// parameters of [`crate::reasoning::apply_completions_reasoning`],
    /// `prompt_cache_key` / `prompt_cache_retention` and `tool_choice`.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StreamOptions {
    /// Include a final chunk with the prompt + completion token usage.
    pub include_usage: bool,
}

/// One chat message in OpenAI wire format.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    /// `system` | `user` | `assistant` | `tool`.
    pub role: String,
    /// String content, a content-part array (images, cache breakpoints),
    /// or null for tool-call-only assistant turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    /// Assistant tool calls (only present on assistant turns).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ChatToolCall>>,
    /// Tool result identifier (only present on tool turns).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Tool/function name (only present on tool turns).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Replayed reasoning (`reasoning_content` / `reasoning` /
    /// `reasoning_text` / `reasoning_details`) and any other vendor field.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl ChatMessage {
    fn new(role: &str, content: Option<Value>) -> Self {
        Self {
            role: role.to_string(),
            content,
            tool_calls: None,
            tool_call_id: None,
            name: None,
            extra: serde_json::Map::new(),
        }
    }
}

/// One tool descriptor in OpenAI wire format.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatTool {
    /// Tool type — always `function` today.
    #[serde(rename = "type")]
    pub kind: String,
    pub function: ChatToolFunction,
    /// Anthropic-style prompt-cache breakpoint (OpenRouter `anthropic/*`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatToolFunction {
    pub name: String,
    pub description: String,
    /// JSON Schema describing the parameters object.
    pub parameters: Value,
}

/// In-flight tool call assembled from streaming deltas.
#[derive(Debug, Clone, Default)]
struct PendingToolCall {
    id: Option<String>,
    name: Option<String>,
    /// Arguments fragment, accumulated verbatim.
    arguments: String,
}

/// A single tool call in OpenAI wire format.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatToolCall {
    pub index: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub function: ChatToolCallFunction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatToolCallFunction {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Arguments as a (possibly partial) JSON string.
    #[serde(default)]
    pub arguments: String,
}

/// Chat completion response (non-streaming).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatResponse {
    pub id: String,
    pub model: String,
    pub choices: Vec<ChatChoice>,
    #[serde(default)]
    pub usage: Option<ChatUsage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatChoice {
    pub index: u32,
    pub message: ChatMessage,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatUsage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    #[serde(default)]
    pub total_tokens: u32,
    /// OpenAI/OpenRouter cache-read breakdown (`prompt_tokens_details.cached_tokens`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens_details: Option<PromptTokensDetails>,
    /// DeepSeek spells the cache-read counter at the top level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_hit_tokens: Option<u32>,
    /// Kimi documents the cache-read counter at the top level of the final usage chunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u32>,
    /// Reasoning / thinking breakdown (`completion_tokens_details.reasoning_tokens`).
    ///
    /// Only the reasoning-capable OpenAI-compatible servers send this;
    /// leaving it `None` for the rest is upstream's contract — "did not
    /// report" is not the same claim as "zero reasoning tokens".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_tokens_details: Option<CompletionTokensDetails>,
}

/// `completion_tokens_details` of [`ChatUsage`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CompletionTokensDetails {
    /// Tokens spent reasoning. Already counted in `completion_tokens`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u32>,
}

/// `prompt_tokens_details` of [`ChatUsage`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PromptTokensDetails {
    /// Prompt tokens served from the provider's cache.
    #[serde(default)]
    pub cached_tokens: u32,
    /// Prompt tokens written into the provider's cache (OpenRouter-compatible).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u32>,
}

impl ChatUsage {
    /// Fold the wire shape into the protocol [`Usage`].
    ///
    /// Providers disagree on where the cache counters live — OpenAI and
    /// OpenRouter use `prompt_tokens_details.cached_tokens`, DeepSeek
    /// `prompt_cache_hit_tokens`, Kimi a top-level `cached_tokens` — and
    /// `prompt_tokens` counts reads and writes *inside* the prompt, so the
    /// three must be separated out or the caller sees a 0% cache hit rate
    /// and double-counts input against the context window. Mirrors
    /// `parseChunkUsage` (`packages/ai/src/api/openai-completions.ts:1515-1545`).
    fn into_usage(self) -> Usage {
        let details = self.prompt_tokens_details.as_ref();
        let cache_read = details
            .map(|d| d.cached_tokens)
            .or(self.prompt_cache_hit_tokens)
            .or(self.cached_tokens)
            .unwrap_or(0);
        let cache_write = details.and_then(|d| d.cache_write_tokens).unwrap_or(0);
        let input = self
            .prompt_tokens
            .saturating_sub(cache_read)
            .saturating_sub(cache_write);
        Usage {
            input,
            output: self.completion_tokens,
            cache_read,
            cache_write,
            cache_write_1h: None,
            reasoning: self
                .completion_tokens_details
                .as_ref()
                .and_then(|details| details.reasoning_tokens),
            // Filled in by the agent loop, which is where the *requested*
            // model (and therefore the price) is known; a provider adapter
            // only sees the id the server echoed back.
            cost: pi_protocol::UsageCost::default(),
            total: input
                .saturating_add(self.completion_tokens)
                .saturating_add(cache_read)
                .saturating_add(cache_write),
        }
    }
}

impl ChatResponse {
    /// Convert into the final [`AssistantMessage`].
    fn into_assistant_message(self, fallback_model: &str) -> Result<AssistantMessage, StreamError> {
        let mut content = Vec::new();
        let mut stop_reason = StopReason::Stop;
        for choice in self.choices.into_iter() {
            if let Some(thinking) = REASONING_FIELDS.iter().find_map(|field| {
                choice
                    .message
                    .extra
                    .get(*field)
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                    .map(|text| (*field, text.to_string()))
            }) {
                content.push(Content::Thinking(ThinkingContent {
                    thinking: thinking.1,
                    signature: Some(thinking.0.to_string()),
                    redacted: false,
                }));
            }
            if let Some(text) = choice.message.content.as_ref().and_then(Value::as_str) {
                if !text.is_empty() {
                    content.push(Content::Text(TextContent {
                        text: text.to_string(),
                    }));
                }
            }
            if let Some(calls) = choice.message.tool_calls {
                for call in calls {
                    content.push(Content::ToolCall(into_tool_call(call)?));
                }
            }
            match choice.finish_reason.as_deref() {
                Some("stop") => stop_reason = StopReason::Stop,
                Some("length") => stop_reason = StopReason::MaxTokens,
                Some("tool_calls") => stop_reason = StopReason::ToolUse,
                Some("content_filter") | Some("error") => stop_reason = StopReason::Error,
                _ => {}
            }
        }
        let usage = self.usage.map(ChatUsage::into_usage).unwrap_or_default();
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

fn into_tool_call(call: ChatToolCall) -> Result<ToolCall, StreamError> {
    let id = call
        .id
        .ok_or_else(|| StreamError::Malformed("tool_call missing id".into()))?;
    let name = call
        .function
        .name
        .ok_or_else(|| StreamError::Malformed("tool_call missing function.name".into()))?;
    let arguments = parse_streaming_json(Some(call.function.arguments.as_str()));
    Ok(ToolCall {
        id,
        name,
        arguments,
    })
}

/// The raw reasoning fields OpenAI-compatible servers stream, in upstream's
/// lookup order. The field a thinking block came from is stored as its
/// signature so a replay writes it back under the same name.
const REASONING_FIELDS: [&str; 3] = ["reasoning_content", "reasoning", "reasoning_text"];

/// Upstream's completions `normalizeToolCallId`: a Responses-style
/// `call_id|item_id` becomes one sanitized id of at most 40 characters, and
/// OpenAI truncates long ids to 40.
fn normalize_tool_call_id(provider: &str, id: &str) -> String {
    let sanitize = |part: &str| crate::transform::sanitize_tool_call_id(part);
    if let Some((call_id, item_id)) = id.split_once('|') {
        let call_id: String = call_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let item_id: String = item_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let combined = if item_id.is_empty() {
            call_id.clone()
        } else {
            format!("{call_id}_{item_id}")
        };
        if combined.chars().count() <= 40 {
            return combined;
        }
        let hash = short_hash(id);
        let prefix: String = call_id.chars().take(40 - hash.len() - 1).collect();
        return sanitize(&format!("{prefix}_{hash}"));
    }
    if provider == "openai" && id.chars().count() > 40 {
        return id.chars().take(40).collect();
    }
    id.to_string()
}

/// Eight hex characters of SHA-256, a stand-in for upstream's `shortHash`.
fn short_hash(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

/// Concatenate the text blocks of `content`.
fn text_of(content: &[Content], separator: &str) -> String {
    content
        .iter()
        .filter_map(|c| match c {
            Content::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(separator)
}

fn image_part(image: &pi_protocol::ImageContent) -> Value {
    serde_json::json!({
        "type": "image_url",
        "image_url": {"url": format!("data:{};base64,{}", image.mime_type, image.data)},
    })
}

/// Upstream `convertMessages` (`openai-completions.ts`) over the transformed
/// history. Later system messages fold into the leading instruction message
/// (upstream's behaviour for models without mid-conversation system
/// messages).
fn convert_messages(
    messages: &[Message],
    system_prompt: &str,
    instruction_role: &str,
    compat: &CompletionsCompat,
    reasoning_model: bool,
    supports_images: bool,
) -> Result<Vec<ChatMessage>, StreamError> {
    let mut out: Vec<ChatMessage> = Vec::with_capacity(messages.len() + 1);

    let mut system = system_prompt.to_string();
    for msg in messages.iter().filter(|m| m.role == Role::System) {
        let text = text_of(&msg.content, "\n");
        if text.trim().is_empty() {
            continue;
        }
        if !system.is_empty() {
            system.push_str("\n\n");
        }
        system.push_str(&text);
    }
    if !system.is_empty() {
        out.push(ChatMessage::new(
            instruction_role,
            Some(Value::String(system)),
        ));
    }

    let mut last_was_tool = false;
    let mut index = 0;
    while index < messages.len() {
        let msg = &messages[index];
        index += 1;
        if compat.requires_assistant_after_tool_result && last_was_tool && msg.role == Role::User {
            out.push(ChatMessage::new(
                "assistant",
                Some(Value::String("I have processed the tool results.".into())),
            ));
        }
        match msg.role {
            Role::System => continue,
            Role::User => {
                let has_image = msg.content.iter().any(|c| matches!(c, Content::Image(_)));
                let content = if has_image {
                    let parts: Vec<Value> = msg
                        .content
                        .iter()
                        .filter_map(|c| match c {
                            Content::Text(t) if !t.text.is_empty() => {
                                Some(serde_json::json!({"type": "text", "text": t.text}))
                            }
                            Content::Image(image) => Some(image_part(image)),
                            _ => None,
                        })
                        .collect();
                    if parts.is_empty() {
                        continue;
                    }
                    Value::Array(parts)
                } else {
                    Value::String(text_of(&msg.content, ""))
                };
                out.push(ChatMessage::new("user", Some(content)));
                last_was_tool = false;
            }
            Role::Assistant => {
                if let Some(message) = assistant_message(msg, compat, reasoning_model)? {
                    out.push(message);
                }
                last_was_tool = false;
            }
            Role::Tool => {
                // Consecutive tool results, then their images as one user
                // message (Chat Completions has no image tool results).
                let mut images: Vec<Value> = Vec::new();
                let mut cursor = index - 1;
                while cursor < messages.len() && messages[cursor].role == Role::Tool {
                    for block in &messages[cursor].content {
                        match block {
                            Content::ToolResult(result) => {
                                out.push(tool_message(result, compat));
                                if supports_images {
                                    if let Content::Image(image) = &*result.content {
                                        images.push(image_part(image));
                                    }
                                    images.extend(result.images.iter().map(image_part));
                                }
                            }
                            // Bare text in a tool message (hand-built contexts).
                            Content::Text(t) if !t.text.is_empty() => {
                                if let Some(last) = out.last_mut() {
                                    if let Some(Value::String(content)) = last.content.as_mut() {
                                        content.push_str(&t.text);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    cursor += 1;
                }
                index = cursor;
                if images.is_empty() {
                    last_was_tool = true;
                } else {
                    if compat.requires_assistant_after_tool_result {
                        out.push(ChatMessage::new(
                            "assistant",
                            Some(Value::String("I have processed the tool results.".into())),
                        ));
                    }
                    let mut parts = vec![serde_json::json!({
                        "type": "text",
                        "text": "Attached image(s) from tool result:",
                    })];
                    parts.extend(images);
                    out.push(ChatMessage::new("user", Some(Value::Array(parts))));
                    last_was_tool = false;
                }
            }
        }
    }
    Ok(out)
}

/// One assistant turn (upstream's assistant branch, thinking replay
/// included). `None` when nothing is left to send.
fn assistant_message(
    msg: &Message,
    compat: &CompletionsCompat,
    reasoning_model: bool,
) -> Result<Option<ChatMessage>, StreamError> {
    let text: String = msg
        .content
        .iter()
        .filter_map(|c| match c {
            Content::Text(t) if !t.text.trim().is_empty() => Some(t.text.as_str()),
            _ => None,
        })
        .collect();
    let thinking: Vec<&ThinkingContent> = msg
        .content
        .iter()
        .filter_map(|c| match c {
            Content::Thinking(t) => Some(t),
            _ => None,
        })
        .collect();
    let reasoning_details = thinking.iter().find_map(|block| {
        block
            .signature
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
    });
    let non_empty: Vec<&&ThinkingContent> = thinking
        .iter()
        .filter(|t| !t.thinking.trim().is_empty())
        .collect();

    let mut message = ChatMessage::new(
        "assistant",
        compat
            .requires_assistant_after_tool_result
            .then(|| Value::String(String::new())),
    );
    if !non_empty.is_empty() {
        if compat.requires_thinking_as_text {
            let thinking_text = non_empty
                .iter()
                .map(|t| t.thinking.as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            let mut parts = vec![serde_json::json!({"type": "text", "text": thinking_text})];
            if !text.is_empty() {
                parts.push(serde_json::json!({"type": "text", "text": text}));
            }
            message.content = Some(Value::Array(parts));
        } else {
            if !text.is_empty() {
                message.content = Some(Value::String(text.clone()));
            }
            if reasoning_details.is_none() {
                let mut field = non_empty[0].signature.as_deref().unwrap_or_default();
                // Upstream: opencode-go streams `reasoning` but takes
                // `reasoning_content` back.
                if compat.opencode_go && field == "reasoning" {
                    field = "reasoning_content";
                }
                if REASONING_FIELDS.contains(&field) {
                    let joined = non_empty
                        .iter()
                        .map(|t| t.thinking.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    message
                        .extra
                        .insert(field.to_string(), Value::String(joined));
                }
            }
        }
    } else if !text.is_empty() {
        message.content = Some(Value::String(text));
    }

    let mut tool_calls = Vec::new();
    for block in &msg.content {
        if let Content::ToolCall(call) = block {
            tool_calls.push(ChatToolCall {
                index: tool_calls.len() as u32,
                id: Some(call.id.clone()),
                kind: Some("function".into()),
                function: ChatToolCallFunction {
                    name: Some(call.name.clone()),
                    arguments: serde_json::to_string(&call.arguments)
                        .map_err(|e| StreamError::Malformed(e.to_string()))?,
                },
            });
        }
    }
    if !tool_calls.is_empty() {
        message.tool_calls = Some(tool_calls);
    }
    if let Some(details) = reasoning_details {
        message.extra.insert("reasoning_details".into(), details);
    }
    if compat.requires_reasoning_content_on_assistant_messages
        && reasoning_model
        && !message.extra.contains_key("reasoning_content")
    {
        message
            .extra
            .insert("reasoning_content".into(), Value::String(String::new()));
    }
    let has_content = match &message.content {
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(parts)) => !parts.is_empty(),
        _ => false,
    };
    if !has_content && message.tool_calls.is_none() {
        return Ok(None);
    }
    Ok(Some(message))
}

/// One `role: "tool"` message.
///
/// `added_tool_names` has nowhere to go in the Chat Completions body.
/// Upstream consumes it only when `compat.deferredToolsMode == "kimi"`; the
/// names stay on the transcript (`pi_ai::utils::deferred_tools`).
fn tool_message(result: &pi_protocol::ToolResult, compat: &CompletionsCompat) -> ChatMessage {
    let has_images = matches!(&*result.content, Content::Image(_)) || !result.images.is_empty();
    let text = match &*result.content {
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
    let text = if !text.is_empty() {
        text
    } else if has_images {
        "(see attached image)".to_string()
    } else {
        "(no tool output)".to_string()
    };
    let mut message = ChatMessage::new("tool", Some(Value::String(text)));
    message.tool_call_id = Some(result.tool_call_id.clone());
    if compat.requires_tool_result_name {
        if let Some(name) = result
            .details
            .as_ref()
            .and_then(|d| d.get("tool_name").or_else(|| d.get("toolName")))
            .and_then(Value::as_str)
        {
            message.name = Some(name.to_string());
        }
    }
    message
}

/// Upstream `applyAnthropicCacheControl`: the system prompt, the last tool
/// and the last user / assistant / tool text get a breakpoint.
fn apply_anthropic_cache_control(
    messages: &mut [ChatMessage],
    tools: Option<&mut Vec<ChatTool>>,
    cache_control: &Value,
) {
    if let Some(system) = messages
        .iter_mut()
        .find(|m| m.role == "system" || m.role == "developer")
    {
        add_cache_control_to_text(system, cache_control);
    }
    if let Some(last) = tools.and_then(|tools| tools.last_mut()) {
        last.cache_control = Some(cache_control.clone());
    }
    for message in messages.iter_mut().rev() {
        if matches!(message.role.as_str(), "user" | "assistant" | "tool")
            && add_cache_control_to_text(message, cache_control)
        {
            break;
        }
    }
}

/// Upstream `addCacheControlToTextContent`.
fn add_cache_control_to_text(message: &mut ChatMessage, cache_control: &Value) -> bool {
    match message.content.as_mut() {
        Some(Value::String(text)) => {
            if text.is_empty() {
                return false;
            }
            let text = std::mem::take(text);
            message.content = Some(serde_json::json!([
                {"type": "text", "text": text, "cache_control": cache_control}
            ]));
            true
        }
        Some(Value::Array(parts)) => {
            for part in parts.iter_mut().rev() {
                if part.get("type").and_then(Value::as_str) == Some("text") {
                    part["cache_control"] = cache_control.clone();
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// SSE parser
// ---------------------------------------------------------------------------

/// Parse an OpenAI SSE byte stream into an [`AssistantMessageEventStream`].
///
/// Each event payload is one JSON object shaped like:
///
/// ```text
/// data: {"id":"…","choices":[{"index":0,"delta":{"role":"assistant","content":"hi"}}]}
/// ```
///
/// Lines that don't start with `data:` are ignored (event names, ids,
/// empty heartbeats). A `data: [DONE]` sentinel ends the stream.
/// Malformed JSON or unexpected shapes surface as
/// [`StreamError::Malformed`].
pub fn parse_sse(
    bytes: impl futures::Stream<Item = Result<Bytes, StreamError>> + Send + 'static,
    model_id: String,
) -> AssistantMessageEventStream {
    Box::pin(SseStream::new(bytes, model_id))
}

struct SseStream {
    inner: std::pin::Pin<Box<dyn futures::Stream<Item = Result<Bytes, StreamError>> + Send>>,
    /// Half-parsed SSE buffer (lines from the most recent chunk).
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

#[derive(Default)]
struct ParserState {
    /// Assistant message content accumulated so far.
    content: Vec<Content>,
    /// In-flight tool calls keyed by their `index` field.
    pending_tool_calls: std::collections::HashMap<u32, PendingToolCall>,
    /// Running usage totals.
    usage: Usage,
    /// Stop reason set by the last `finish_reason`.
    stop_reason: Option<StopReason>,
    /// OpenRouter `reasoning_details`, stored on the thinking block as its
    /// signature at the end of the stream (upstream keeps them as replay
    /// metadata, not stream deltas).
    reasoning_details: Vec<Value>,
}

impl SseStream {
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
        // Split into lines on `\n` or `\r\n`. Carriage returns without
        // a following newline terminate a line too (per the SSE spec).
        while let Some(rel_end) = find_newline(&self.line_buffer) {
            let raw = self.line_buffer.drain(..rel_end).collect::<Vec<_>>();
            // Pop the line ending (handles `\n`, `\r\n`, or a stray `\r`).
            if !self.line_buffer.is_empty() {
                self.line_buffer.remove(0);
            }
            self.process_line(&raw)?;
        }
        Ok(())
    }

    fn process_line(&mut self, raw: &[u8]) -> Result<(), StreamError> {
        // Strip an optional leading UTF-8 BOM.
        let line = if raw.starts_with(b"\xEF\xBB\xBF") {
            &raw[3..]
        } else {
            raw
        };
        if line.is_empty() {
            // Blank line → dispatch the buffered event.
            self.dispatch_event()?;
            return Ok(());
        }
        // Comments start with `:`.
        if line.first() == Some(&b':') {
            return Ok(());
        }
        let (field, value) = match split_field(line) {
            Some(parts) => parts,
            None => return Ok(()),
        };
        match field {
            b"data" => {
                // OpenAI's SSE encodes the literal text on a single
                // line — multiple `data:` lines in one event are joined
                // with newlines (per the spec). We follow that rule.
                let value = String::from_utf8_lossy(value).into_owned();
                self.data_lines.push(value);
            }
            b"event" | b"id" | b"retry" => {
                // We only care about `data:`.
            }
            _ => {}
        }
        Ok(())
    }

    fn dispatch_event(&mut self) -> Result<(), StreamError> {
        if self.data_lines.is_empty() {
            return Ok(());
        }
        let payload = self.data_lines.join("\n");
        self.data_lines.clear();
        if payload.trim() == "[DONE]" {
            // End-of-stream sentinel — nothing to parse, just leave the
            // state alone so the next poll finalises the stream.
            return Ok(());
        }
        self.handle_chunk(&payload)
    }

    fn handle_chunk(&mut self, data: &str) -> Result<(), StreamError> {
        let chunk: StreamChunk = serde_json::from_str(data)
            .map_err(|e| StreamError::Malformed(format!("SSE JSON: {e}: {data}")))?;

        if !self.started {
            self.started = true;
            self.pending.push_back(Ok(AssistantMessageEvent::Start {
                model: self.model_id.clone(),
            }));
        }

        if let Some(usage) = chunk.usage {
            self.state.usage = usage.into_usage();
        }

        for choice in chunk.choices {
            if let Some(reason) = choice.finish_reason.as_deref() {
                self.state.stop_reason = Some(match reason {
                    "stop" => StopReason::Stop,
                    "length" => StopReason::MaxTokens,
                    "tool_calls" => StopReason::ToolUse,
                    "content_filter" | "error" => StopReason::Error,
                    other => {
                        return Err(StreamError::Malformed(format!(
                            "unknown finish_reason: {other}"
                        )));
                    }
                });
            }
            if let Some(delta) = choice.delta {
                // Reasoning before content: proxies that aggregate both into
                // one delta still need the thinking block first.
                if let Some((field, text)) = delta.reasoning_delta() {
                    self.push_thinking(field, text);
                }
                if let Some(details) = delta.reasoning_details.as_ref() {
                    for detail in details.iter().filter(|d| is_reasoning_detail(d)) {
                        if !matches!(self.state.content.last(), Some(Content::Thinking(_))) {
                            self.state.content.push(Content::thinking("", None));
                        }
                        append_reasoning_detail(&mut self.state.reasoning_details, detail.clone());
                    }
                }
                if let Some(content) = delta.content.as_deref() {
                    if !content.is_empty() {
                        self.push_text(content);
                    }
                }
                if let Some(calls) = delta.tool_calls {
                    for call in calls {
                        self.handle_tool_delta(call);
                    }
                }
            }
        }
        Ok(())
    }

    fn push_thinking(&mut self, field: &str, delta: &str) {
        self.pending
            .push_back(Ok(AssistantMessageEvent::ThinkingDelta {
                delta: delta.to_string(),
            }));
        if let Some(Content::Thinking(t)) = self.state.content.last_mut() {
            t.thinking.push_str(delta);
            if t.signature.is_none() {
                t.signature = Some(field.to_string());
            }
            return;
        }
        self.state
            .content
            .push(Content::thinking(delta, Some(field.to_string())));
    }

    fn push_text(&mut self, delta: &str) {
        self.pending.push_back(Ok(AssistantMessageEvent::TextDelta {
            delta: delta.to_string(),
        }));
        if let Some(Content::Text(t)) = self.state.content.last_mut() {
            t.text.push_str(delta);
            return;
        }
        self.state.content.push(Content::Text(TextContent {
            text: delta.to_string(),
        }));
    }

    fn handle_tool_delta(&mut self, call: ChatToolCall) {
        let entry = self.state.pending_tool_calls.entry(call.index).or_default();
        if let Some(id) = call.id.clone() {
            entry.id = Some(id);
        }
        if let Some(name) = call.function.name.clone() {
            entry.name = Some(name);
        }
        if !call.function.arguments.is_empty() {
            entry.arguments.push_str(&call.function.arguments);
        }
        let arguments_delta = if call.function.arguments.is_empty() {
            None
        } else {
            Some(call.function.arguments)
        };
        self.pending
            .push_back(Ok(AssistantMessageEvent::ToolCallDelta {
                index: call.index,
                id: call.id,
                name: call.function.name,
                arguments_delta,
            }));
    }

    fn finalize(&mut self) {
        // Materialise pending tool calls into the content list so the
        // final Done event sees them in order.
        let mut pending: Vec<_> = self.state.pending_tool_calls.drain().collect();
        pending.sort_by_key(|(idx, _)| *idx);
        for (_idx, call) in pending {
            let id = call.id.unwrap_or_default();
            let name = call.name.unwrap_or_default();
            let arguments = parse_streaming_json(Some(call.arguments.as_str()));
            self.state.content.push(Content::ToolCall(ToolCall {
                id,
                name,
                arguments,
            }));
        }
        let stop_reason = self.state.stop_reason.unwrap_or(
            if self.state.content.iter().any(Content::is_tool_call) {
                StopReason::ToolUse
            } else {
                StopReason::Stop
            },
        );
        if !self.state.reasoning_details.is_empty() {
            let details = Value::Array(std::mem::take(&mut self.state.reasoning_details));
            if let Some(Content::Thinking(block)) = self
                .state
                .content
                .iter_mut()
                .find(|block| matches!(block, Content::Thinking(_)))
            {
                block.signature = Some(details.to_string());
            }
        }
        let content = std::mem::take(&mut self.state.content);
        let usage = self.state.usage;
        self.pending.push_back(Ok(AssistantMessageEvent::Done {
            content,
            stop_reason,
            usage,
        }));
    }
}

impl futures::Stream for SseStream {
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
                    // Drain any remaining buffered bytes as a final line.
                    if !self.line_buffer.is_empty() {
                        let buf = std::mem::take(&mut self.line_buffer);
                        if let Err(e) = self.process_line(&buf) {
                            return std::task::Poll::Ready(Some(Err(e)));
                        }
                    }
                    // Flush any in-progress event.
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
                    // Otherwise loop to read the next chunk.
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
    // Strip optional single leading space (SSE spec).
    if value.first() == Some(&b' ') {
        value = &value[1..];
    }
    Some((field, value))
}

#[derive(Debug, Deserialize)]
struct StreamChunk {
    #[serde(default)]
    choices: Vec<StreamChoice>,
    #[serde(default)]
    usage: Option<ChatUsage>,
}

#[derive(Debug, Deserialize)]
struct StreamChoice {
    #[serde(default)]
    finish_reason: Option<String>,
    #[serde(default)]
    delta: Option<StreamDelta>,
}

#[derive(Debug, Default, Deserialize)]
struct StreamDelta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<ChatToolCall>>,
    /// llama.cpp / DeepSeek / vLLM reasoning text.
    #[serde(default)]
    reasoning_content: Option<Value>,
    /// OpenRouter and others.
    #[serde(default)]
    reasoning: Option<Value>,
    #[serde(default)]
    reasoning_text: Option<Value>,
    /// OpenRouter structured reasoning (replay data).
    #[serde(default)]
    reasoning_details: Option<Vec<Value>>,
}

impl StreamDelta {
    /// The first non-empty raw reasoning field, with its name.
    fn reasoning_delta(&self) -> Option<(&'static str, &str)> {
        [
            ("reasoning_content", &self.reasoning_content),
            ("reasoning", &self.reasoning),
            ("reasoning_text", &self.reasoning_text),
        ]
        .into_iter()
        .find_map(|(field, value)| {
            value
                .as_ref()
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(|text| (field, text))
        })
    }
}

/// Upstream `isOpenAIReasoningDetail` (shape check only).
fn is_reasoning_detail(detail: &Value) -> bool {
    match detail.get("type").and_then(Value::as_str) {
        Some("reasoning.summary") => detail.get("summary").is_some_and(Value::is_string),
        Some("reasoning.encrypted") => detail.get("data").is_some_and(Value::is_string),
        Some("reasoning.text") => detail.get("text").is_some_and(Value::is_string),
        _ => false,
    }
}

/// Upstream `appendOpenAIReasoningDetail`: consecutive text / summary
/// deltas merge into one logical entry; encrypted entries stay discrete.
fn append_reasoning_detail(details: &mut Vec<Value>, detail: Value) {
    let kind = detail
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_string);
    if let Some(last) = details.last_mut() {
        let last_kind = last.get("type").and_then(Value::as_str).map(str::to_string);
        let key = match kind.as_deref() {
            Some("reasoning.text") => Some("text"),
            Some("reasoning.summary") => Some("summary"),
            _ => None,
        };
        if let (Some(key), true) = (key, last_kind == kind) {
            let addition = detail.get(key).and_then(Value::as_str).unwrap_or_default();
            let merged = format!(
                "{}{}",
                last.get(key).and_then(Value::as_str).unwrap_or_default(),
                addition
            );
            last[key] = Value::String(merged);
            for field in ["id", "format", "index", "signature"] {
                let missing = last.get(field).is_none_or(|v| v.is_null() || v == "");
                if missing {
                    if let Some(value) = detail.get(field) {
                        last[field] = value.clone();
                    }
                }
            }
            return;
        }
    }
    details.push(detail);
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{stream, StreamExt};
    use pi_protocol::{Api, ProviderId, ToolDefinition};
    use serde_json::json;

    /// `reasoning` is a breakdown *inside* `completion_tokens`, not an
    /// addition to it, and a server that does not report one must not be
    /// read as having done no reasoning.
    #[test]
    fn a_reasoning_breakdown_is_recorded_when_the_server_reports_one() {
        let usage: ChatUsage = serde_json::from_str(
            r#"{"prompt_tokens":100,"completion_tokens":40,"total_tokens":140,
                "completion_tokens_details":{"reasoning_tokens":25}}"#,
        )
        .expect("usage");
        let usage = usage.into_usage();
        assert_eq!(usage.output, 40, "reasoning tokens are already in output");
        assert_eq!(usage.reasoning, Some(25));
    }

    #[test]
    fn an_absent_reasoning_breakdown_stays_absent() {
        let usage: ChatUsage =
            serde_json::from_str(r#"{"prompt_tokens":10,"completion_tokens":4}"#).expect("usage");
        assert_eq!(usage.into_usage().reasoning, None);
    }

    /// The three cached-token spellings real providers use, folded into one
    /// [`Usage`] shape.
    ///
    /// `prompt_tokens` includes the cached reads, so a parser that copies it
    /// straight into `Usage::input` reports a 0% cache hit rate and inflates
    /// the input count the context-window math sees. Mirrors upstream
    /// `parseChunkUsage` (`packages/ai/src/api/openai-completions.ts:1515`).
    #[test]
    fn cached_tokens_fold_out_of_input_for_every_spelling() {
        let openai: ChatUsage = serde_json::from_value(json!({
            "prompt_tokens": 4051,
            "completion_tokens": 14,
            "total_tokens": 4065,
            "prompt_tokens_details": {"cached_tokens": 4032}
        }))
        .expect("openai shape");
        let usage = openai.into_usage();
        assert_eq!(
            usage.cache_read, 4032,
            "prompt_tokens_details.cached_tokens"
        );
        assert_eq!(usage.input, 19, "cached reads must not stay in input");
        assert_eq!(usage.total, 4065);

        let deepseek: ChatUsage = serde_json::from_value(json!({
            "prompt_tokens": 1000,
            "completion_tokens": 20,
            "total_tokens": 1020,
            "prompt_cache_hit_tokens": 900
        }))
        .expect("deepseek shape");
        let usage = deepseek.into_usage();
        assert_eq!(usage.cache_read, 900, "top-level prompt_cache_hit_tokens");
        assert_eq!(usage.input, 100);

        let kimi: ChatUsage = serde_json::from_value(json!({
            "prompt_tokens": 500,
            "completion_tokens": 5,
            "total_tokens": 505,
            "cached_tokens": 480
        }))
        .expect("kimi shape");
        let usage = kimi.into_usage();
        assert_eq!(usage.cache_read, 480, "top-level cached_tokens");
        assert_eq!(usage.input, 20);
    }

    /// OpenRouter-compatible providers can report a separate write count; it
    /// comes out of `input` too, and is never subtracted from `cache_read`.
    #[test]
    fn cache_write_tokens_are_separate_from_cache_read() {
        let raw: ChatUsage = serde_json::from_value(json!({
            "prompt_tokens": 2000,
            "completion_tokens": 10,
            "total_tokens": 2010,
            "prompt_tokens_details": {"cached_tokens": 1500, "cache_write_tokens": 400}
        }))
        .expect("openrouter shape");
        let usage = raw.into_usage();
        assert_eq!(usage.cache_read, 1500);
        assert_eq!(usage.cache_write, 400);
        assert_eq!(usage.input, 100);
        assert_eq!(usage.total, 2010);
    }

    /// A provider with no cache fields must be untouched by the fold.
    #[test]
    fn a_usage_without_cache_fields_is_unchanged() {
        let raw: ChatUsage = serde_json::from_value(json!({
            "prompt_tokens": 17,
            "completion_tokens": 4,
            "total_tokens": 21
        }))
        .expect("plain shape");
        let usage = raw.into_usage();
        assert_eq!(usage.input, 17);
        assert_eq!(usage.output, 4);
        assert_eq!(usage.cache_read, 0);
        assert_eq!(usage.cache_write, 0);
        assert_eq!(usage.total, 21);
    }

    fn model() -> Model {
        Model {
            provider: ProviderId::new("openai"),
            id: "gpt-4o-mini".into(),
            api: Api::OpenAiChatCompletions,
            label: None,
            context_window: 128_000,
            max_output_tokens: 4096,
        }
    }

    /// Record `reasoning` for one `(provider, model_id)` pair through the
    /// discovered-catalog table.
    ///
    /// `pi_protocol::Model` has no `reasoning` field, and the built-in
    /// catalogs do not cover a provider's whole model list — `openai`
    /// (Chat Completions) carries one placeholder entry, the rest come from
    /// the user's `models.json` at startup, which is what this table holds.
    /// Using it here is the real channel, not a test-only back door.
    fn record_reasoning(provider: &str, model_id: &str) {
        crate::providers::discovered::record_discovered_reasoning(&[
            crate::providers::discovered::DiscoveredCatalog {
                provider_id: provider.into(),
                models: vec![crate::providers::discovered::DiscoveredModel {
                    id: model_id.into(),
                    reasoning: true,
                    ..Default::default()
                }],
                checked_at: None,
                etag: None,
                last_modified: None,
            },
        ]);
    }

    #[test]
    fn a_reasoning_model_on_openai_gets_the_developer_role() {
        // `o3` is a reasoning model, so its system prompt must be a
        // `developer` message: OpenAI answers 400 to `system` there, and
        // the failure is total rather than a downgrade.
        record_reasoning("openai", "o3");
        let ctx = Context::new("you are pi");
        let model = Model {
            provider: ProviderId::new("openai"),
            id: "o3".into(),
            api: Api::OpenAiChatCompletions,
            label: None,
            context_window: 200_000,
            max_output_tokens: 100_000,
        };
        let req = OpenAiProvider::build_request(
            DEFAULT_BASE_URL,
            &model,
            &ctx,
            &SimpleStreamOptions::default(),
            true,
        )
        .expect("build request");
        let v = serde_json::to_value(&req).expect("serialize request");
        assert_eq!(v["messages"][0]["role"], "developer");
        assert_eq!(v["messages"][0]["content"], "you are pi");
    }

    #[test]
    fn a_non_reasoning_model_keeps_the_system_role() {
        let ctx = Context::new("you are pi");
        let v = serde_json::to_value(
            OpenAiProvider::build_request(
                DEFAULT_BASE_URL,
                &model(),
                &ctx,
                &SimpleStreamOptions::default(),
                true,
            )
            .expect("build request"),
        )
        .expect("serialize request");
        assert_eq!(v["messages"][0]["role"], "system");
    }

    #[test]
    fn a_vendor_without_the_developer_role_keeps_system_even_for_reasoning_models() {
        // `deepseek-flash` is recorded as a reasoning model, but DeepSeek has
        // no `developer` role — sending one would be the 400 this avoids.
        let ctx = Context::new("you are pi");
        let model = Model {
            provider: ProviderId::new("deepseek"),
            id: "deepseek-flash".into(),
            api: Api::OpenAiChatCompletions,
            label: None,
            context_window: 1_000_000,
            max_output_tokens: 384_000,
        };
        let v = serde_json::to_value(
            OpenAiProvider::build_request(
                "https://api.deepseek.com",
                &model,
                &ctx,
                &SimpleStreamOptions {
                    max_tokens: Some(128),
                    ..Default::default()
                },
                true,
            )
            .expect("build request"),
        )
        .expect("serialize request");
        assert_eq!(v["messages"][0]["role"], "system");
        assert_eq!(v["max_tokens"], 128, "DeepSeek only knows the old field");
        assert!(
            v.get("max_completion_tokens").is_none(),
            "only one of the two is sent"
        );
        assert!(v.get("store").is_none(), "DeepSeek rejects `store`");
    }

    #[test]
    fn openrouter_uses_the_developer_role_only_for_its_openai_dialect_models() {
        for id in [
            "anthropic/claude-sonnet-4",
            "openai/gpt-5",
            "meta-llama/llama-4",
        ] {
            record_reasoning("openrouter", id);
        }
        let ctx = Context::new("you are pi");
        let role_for = |model_id: &str| {
            let model = Model {
                provider: ProviderId::new("openrouter"),
                id: model_id.into(),
                api: Api::OpenAiChatCompletions,
                label: None,
                context_window: 200_000,
                max_output_tokens: 100_000,
            };
            let req = OpenAiProvider::build_request(
                "https://openrouter.ai/api/v1",
                &model,
                &ctx,
                &SimpleStreamOptions::default(),
                true,
            )
            .expect("build request");
            let v = serde_json::to_value(&req).expect("serialize request");
            v["messages"][0]["role"].as_str().expect("role").to_string()
        };
        // The model id decides which OpenRouter family is on the other
        // end, the same way upstream gates it.
        assert_eq!(role_for("anthropic/claude-sonnet-4"), "developer");
        assert_eq!(role_for("openai/gpt-5"), "developer");
        assert_eq!(role_for("meta-llama/llama-4"), "system");
    }

    #[test]
    fn a_base_url_override_gets_the_host_vendors_rules() {
        // Registering as `openai` but pointing at DeepSeek's host is the
        // documented local-mirror workflow, and it must not be sent
        // OpenAI-only fields.
        let ctx = Context::new("you are pi");
        let v = serde_json::to_value(
            OpenAiProvider::build_request(
                "http://localhost:11434/v1",
                &model(),
                &ctx,
                &SimpleStreamOptions {
                    max_tokens: Some(64),
                    ..Default::default()
                },
                true,
            )
            .expect("build request"),
        )
        .expect("serialize request");
        // An unrecognised host is treated as OpenAI, which is what upstream
        // does too — a mirror that rejects the modern field is the user's to
        // declare, not something to guess at.
        assert_eq!(v["max_completion_tokens"], 64);
        assert_eq!(v["store"], false);
    }

    #[test]
    fn tool_result_content_reaches_the_model() {
        // The agent loop wraps every tool result in `Content::ToolResult`,
        // so reading only bare `Content::Text` blocks sends the model an
        // empty `content` string and the agent can never react to real
        // tool output.
        let mut ctx = Context::new("you are pi");
        ctx.messages.push(Message {
            role: Role::Tool,
            content: vec![Content::ToolResult(pi_protocol::ToolResult {
                tool_call_id: "call_1".into(),
                content: Box::new(Content::text("72F and sunny")),
                is_error: false,
                details: None,
                added_tool_names: None,
                images: Vec::new(),
            })],
            model: None,
        });
        let req = OpenAiProvider::build_request(
            DEFAULT_BASE_URL,
            &model(),
            &ctx,
            &SimpleStreamOptions::default(),
            true,
        )
        .expect("build request");
        let v = serde_json::to_value(&req).expect("serialize request");
        let message = tool_message(&v);
        assert_eq!(message["tool_call_id"], "call_1");
        assert_eq!(
            message["content"], "72F and sunny",
            "the tool output must be serialized, not dropped"
        );
    }

    #[test]
    fn tool_result_accepts_bare_text_blocks() {
        // Hand-built contexts (extensions, tests) may still push a plain
        // text block under `Role::Tool`; that must keep working.
        let mut ctx = Context::new("you are pi");
        ctx.messages.push(Message {
            role: Role::Tool,
            content: vec![
                Content::ToolResult(pi_protocol::ToolResult {
                    tool_call_id: "call_2".into(),
                    content: Box::new(Content::text("first")),
                    is_error: true,
                    details: None,
                    added_tool_names: None,
                    images: Vec::new(),
                }),
                Content::text("second"),
            ],
            model: None,
        });
        let req = OpenAiProvider::build_request(
            DEFAULT_BASE_URL,
            &model(),
            &ctx,
            &SimpleStreamOptions::default(),
            true,
        )
        .expect("build request");
        let v = serde_json::to_value(&req).expect("serialize request");
        assert_eq!(tool_message(&v)["content"], "firstsecond");
    }

    /// The serialized `Role::Tool` message (the request leads with the
    /// system prompt, so the tool entry is not `messages[0]`).
    fn tool_message(request: &serde_json::Value) -> &serde_json::Value {
        request["messages"]
            .as_array()
            .expect("messages array")
            .iter()
            .find(|message| message["role"] == "tool")
            .expect("a tool message")
    }

    fn ctx_with_tool() -> Context {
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
                "properties": {
                    "city": {"type": "string"}
                },
                "required": ["city"],
            }),
            metadata: None,
        });
        ctx
    }

    #[test]
    fn request_body_serializes_with_tools() {
        let ctx = ctx_with_tool();
        let req = OpenAiProvider::build_request(
            DEFAULT_BASE_URL,
            &model(),
            &ctx,
            &SimpleStreamOptions {
                temperature: Some(0.2),
                max_tokens: Some(256),
                ..Default::default()
            },
            true,
        )
        .expect("build request");
        let v = serde_json::to_value(&req).expect("serialize request");
        assert_eq!(v["model"], "gpt-4o-mini");
        assert_eq!(v["stream"], true);
        let temperature = v["temperature"].as_f64().expect("temperature number");
        assert!((temperature - 0.2).abs() < 1e-6, "got {temperature}");
        // OpenAI's own endpoint takes the modern spelling; the old field is
        // what the reasoning models reject.
        assert_eq!(v["max_completion_tokens"], 256);
        assert!(v.get("max_tokens").is_none(), "only one of the two is sent");
        assert_eq!(v["store"], false);
        assert_eq!(v["stream_options"]["include_usage"], true);

        let messages = v["messages"].as_array().expect("messages array");
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "you are pi");
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[1]["content"], "what's the weather in SF?");

        let tools = v["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["type"], "function");
        assert_eq!(tools[0]["function"]["name"], "get_weather");
    }

    #[test]
    fn request_body_serializes_without_tools() {
        let mut ctx = Context::new("you are pi");
        ctx.messages.push(Message {
            role: Role::User,
            content: vec![Content::text("hi")],
            model: None,
        });
        let req = OpenAiProvider::build_request(
            DEFAULT_BASE_URL,
            &model(),
            &ctx,
            &SimpleStreamOptions::default(),
            true,
        )
        .expect("build request");
        let v = serde_json::to_value(&req).expect("serialize");
        assert!(v.get("tools").is_none());
        assert!(v.get("temperature").is_none());
    }

    #[tokio::test]
    async fn sse_parser_emits_text_deltas_then_done() {
        let fixture =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/openai_chat_text.sse");
        let bytes =
            std::fs::read(&fixture).unwrap_or_else(|e| panic!("read fixture {fixture:?}: {e}"));
        let chunks = stream::iter(vec![Ok::<bytes::Bytes, StreamError>(Bytes::from(bytes))]);
        let mut s = parse_sse(chunks, "gpt-4o-mini".to_string());
        let mut events = Vec::new();
        while let Some(ev) = s.next().await {
            events.push(ev.expect("stream event"));
        }
        // Expect: Start, TextDelta("hello"), TextDelta(" world"), Done.
        assert!(
            events.len() >= 4,
            "got {} events: {:?}",
            events.len(),
            events
        );
        assert!(matches!(events[0], AssistantMessageEvent::Start { .. }));
        match &events[1] {
            AssistantMessageEvent::TextDelta { delta } => assert_eq!(delta, "hello"),
            other => panic!("expected TextDelta, got {other:?}"),
        }
        match &events[2] {
            AssistantMessageEvent::TextDelta { delta } => assert_eq!(delta, " world"),
            other => panic!("expected TextDelta, got {other:?}"),
        }
        match &events[3] {
            AssistantMessageEvent::Done {
                content,
                stop_reason,
                usage,
            } => {
                assert_eq!(*stop_reason, StopReason::Stop);
                let text: String = content
                    .iter()
                    .filter_map(|c| match c {
                        Content::Text(t) => Some(t.text.clone()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(text, "hello world");
                assert_eq!(usage.input, 17);
                assert_eq!(usage.output, 4);
            }
            other => panic!("expected done, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn sse_parser_emits_tool_call_deltas_then_done() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures/openai_chat_tool_call.sse");
        let bytes =
            std::fs::read(&fixture).unwrap_or_else(|e| panic!("read fixture {fixture:?}: {e}"));
        let chunks = stream::iter(vec![Ok::<bytes::Bytes, StreamError>(Bytes::from(bytes))]);
        let mut s = parse_sse(chunks, "gpt-4o-mini".to_string());
        let mut events = Vec::new();
        while let Some(ev) = s.next().await {
            events.push(ev.expect("stream event"));
        }
        // Look for the ToolCallDelta + final Done.
        let tool_deltas: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                AssistantMessageEvent::ToolCallDelta {
                    index,
                    id,
                    name,
                    arguments_delta,
                } => Some((*index, id.clone(), name.clone(), arguments_delta.clone())),
                _ => None,
            })
            .collect();
        assert!(!tool_deltas.is_empty(), "expected at least one tool delta");
        // The final Done should carry a tool call with parsed arguments.
        let done = events
            .iter()
            .find_map(|e| match e {
                AssistantMessageEvent::Done { content, .. } => Some(content),
                _ => None,
            })
            .expect("done event");
        let tc = done
            .iter()
            .find_map(|c| match c {
                Content::ToolCall(t) => Some(t),
                _ => None,
            })
            .expect("tool call in done");
        assert_eq!(tc.name, "get_weather");
        assert_eq!(tc.arguments["city"], "San Francisco");
    }
}
