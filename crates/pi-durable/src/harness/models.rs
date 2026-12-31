//! Model access of the harness. The TypeScript harness takes a pi-ai `Models` (catalog, credentials, streaming);
//! `pi-ai` here splits that into a catalog (`pi_ai::Models`) and a `StreamFn`, and its messages are not the
//! TypeScript shape the durable store keeps. [`HarnessModels`] is the harness's view of both: messages are raw JSON
//! (the TypeScript `Message` shape), and [`PiAiModels`] adapts a `pi_ai` catalog and stream function to it.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;
use pi_chord::context::AbortSignal;
use pi_protocol::{
    AssistantMessageEvent, Content, Message, ProviderId, Role, StopReason, ToolDefinition,
    ToolResult as ProtocolToolResult,
};
use serde_json::{json, Value};

use super::messages::{get_current_tools, replay_sections, role, system_message_text};
use crate::error::{Error, Result};
use crate::types::JsonObject;

/// A resolved model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelInfo {
    /// Provider id.
    pub provider: String,
    /// Model id.
    pub id: String,
    /// API family name.
    pub api: String,
    /// Context window in tokens; 0 when unknown.
    pub context_window: u64,
    /// Largest output in tokens; 0 when unknown.
    pub max_tokens: u64,
}

/// Request options of one provider call. `extra` carries the curated `ConversationStreamOptions` as JSON.
#[derive(Clone, Debug, Default)]
pub struct StreamOptions {
    /// Curated request options (`transport`, `timeoutMs`, `maxRetries`, `headers`, `metadata`, `cacheRetention`, ...).
    pub extra: JsonObject,
    /// Provider-side session identity, for prompt caching.
    pub session_id: Option<String>,
    /// Reasoning level; absent for `off`.
    pub reasoning: Option<String>,
    /// Output token limit.
    pub max_tokens: Option<u64>,
    /// Cancellation of the request.
    pub signal: Option<AbortSignal>,
}

/// Receives each partial assistant message of a streaming request.
pub type PartialSink<'a> = &'a (dyn Fn(&Value) + Send + Sync);

/// Model catalog and streaming used by generation and compaction.
#[async_trait]
pub trait HarnessModels: Send + Sync {
    /// Resolve `(provider, model_id)`.
    fn get_model(&self, provider: &str, model_id: &str) -> Option<ModelInfo>;

    /// Run one request over `messages` (the full transcript, system messages included) and return the terminal
    /// assistant message as pi-ai JSON. Provider failures are encoded in the message (`stopReason: "error"`).
    async fn stream(
        &self,
        model: &ModelInfo,
        messages: &[Value],
        options: &StreamOptions,
        on_partial: PartialSink<'_>,
    ) -> Result<Value>;

    /// Fetch the response a provider deferred: `handle` is the `deferred` object of an assistant message whose
    /// `stopReason` is `deferred` (`provider`, `modelId`, `api`, `id`, optional `expiresAt`, `pollAfterMs`, `data`).
    /// Returns the terminal assistant message, which may be deferred again. The Rust `pi-ai` has no deferred
    /// responses, so the default fails; a model layer that emits `deferred` messages overrides it.
    async fn fetch_deferred(
        &self,
        model: &ModelInfo,
        handle: &Value,
        signal: Option<AbortSignal>,
    ) -> Result<Value> {
        let _ = (handle, signal);
        Err(Error::msg(format!(
            "Model {}/{} does not support deferred responses",
            model.provider, model.id
        )))
    }

    /// Cancel a deferred response at the provider. The default does nothing.
    async fn cancel_deferred(
        &self,
        model: &ModelInfo,
        handle: &Value,
        signal: Option<AbortSignal>,
    ) -> Result<()> {
        let _ = (model, handle, signal);
        Ok(())
    }
}

/// Shared handle to a model layer.
pub type Models = Arc<dyn HarnessModels>;

/// [`HarnessModels`] over a `pi_ai` catalog and stream function.
pub struct PiAiModels {
    models: pi_ai::Models,
    stream_fn: pi_ai::SharedStreamFn,
    now: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl PiAiModels {
    /// Adapt a catalog and a stream function.
    pub fn new(models: pi_ai::Models, stream_fn: pi_ai::SharedStreamFn) -> Self {
        PiAiModels {
            models,
            stream_fn,
            now: Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |elapsed| elapsed.as_millis() as u64)
            }),
        }
    }
}

fn convert_blocks(blocks: &[Value]) -> Vec<Content> {
    blocks
        .iter()
        .filter_map(|block| match block.get("type").and_then(Value::as_str)? {
            "text" => Some(Content::text(
                block.get("text").and_then(Value::as_str).unwrap_or(""),
            )),
            "thinking" => Some(Content::Thinking(pi_protocol::ThinkingContent {
                thinking: block
                    .get("thinking")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                signature: block
                    .get("thinkingSignature")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                redacted: block
                    .get("redacted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })),
            "image" => Some(Content::Image(pi_protocol::ImageContent {
                mime_type: block
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                data: block
                    .get("data")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            })),
            "toolCall" => Some(Content::ToolCall(pi_protocol::ToolCall {
                id: block
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                name: block
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                arguments: block.get("arguments").cloned().unwrap_or_else(|| json!({})),
            })),
            _ => None,
        })
        .collect()
}

fn convert_content(content: &Value) -> Vec<Content> {
    match content {
        Value::String(text) => vec![Content::text(text.clone())],
        Value::Array(blocks) => convert_blocks(blocks),
        _ => Vec::new(),
    }
}

/// A tool result's blocks as the protocol's single `content` plus extra `images`: every text block is kept (joined
/// by a newline), every image is kept, and with no text the first image is the content.
fn tool_result_content(content: &Value) -> (Content, Vec<pi_protocol::ImageContent>) {
    let mut texts: Vec<String> = Vec::new();
    let mut images: Vec<pi_protocol::ImageContent> = Vec::new();
    for block in convert_content(content) {
        match block {
            Content::Text(text) => texts.push(text.text),
            Content::Image(image) => images.push(image),
            _ => {}
        }
    }
    if !texts.is_empty() || images.is_empty() {
        return (Content::text(texts.join("\n")), images);
    }
    let first = images.remove(0);
    (Content::Image(first), images)
}

/// The pi_protocol request context of a transcript: replayed prompt sections, current tools, conversation messages.
pub fn to_protocol_context(messages: &[Value]) -> pi_protocol::Context {
    let mut prompt: Vec<String> = Vec::new();
    for message in messages.iter().filter(|message| role(message) == "system") {
        let content = system_message_text(
            &json!({"content": message.get("content").cloned().unwrap_or(Value::Null)}),
        );
        if !content.is_empty() {
            prompt.push(content);
        }
    }
    prompt.extend(replay_sections(messages).into_values());
    let tools = get_current_tools(messages)
        .into_iter()
        .map(|tool| ToolDefinition {
            name: tool
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            label: tool
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            description: tool
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            parameters: tool.get("parameters").cloned().unwrap_or_else(|| json!({})),
            metadata: None,
        })
        .collect();
    let mut context = pi_protocol::Context::new(prompt.join("\n\n"));
    context.tools = tools;
    for message in messages {
        match role(message) {
            "user" => context.messages.push(Message {
                role: Role::User,
                content: convert_content(message.get("content").unwrap_or(&Value::Null)),
                model: None,
            }),
            "assistant" => context.messages.push(Message {
                role: Role::Assistant,
                content: convert_content(message.get("content").unwrap_or(&Value::Null)),
                model: message
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            }),
            "toolResult" => {
                let (content, images) =
                    tool_result_content(message.get("content").unwrap_or(&Value::Null));
                context.messages.push(Message {
                    role: Role::Tool,
                    content: vec![Content::ToolResult(ProtocolToolResult {
                        tool_call_id: message
                            .get("toolCallId")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                        content: Box::new(content),
                        is_error: message
                            .get("isError")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        details: message.get("details").cloned(),
                        added_tool_names: message
                            .get("addedToolNames")
                            .and_then(Value::as_array)
                            .map(|names| {
                                names
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_owned)
                                    .collect()
                            }),
                        images,
                    })],
                    model: None,
                });
            }
            _ => {}
        }
    }
    context
}

fn content_to_json(content: &[Content]) -> Vec<Value> {
    content
        .iter()
        .filter_map(|block| match block {
            Content::Text(text) => Some(json!({"type": "text", "text": text.text})),
            Content::Thinking(thinking) => {
                let mut value = json!({"type": "thinking", "thinking": thinking.thinking});
                if let Some(signature) = &thinking.signature {
                    value["thinkingSignature"] = json!(signature);
                }
                if thinking.redacted {
                    value["redacted"] = json!(true);
                }
                Some(value)
            }
            Content::ToolCall(call) => {
                Some(json!({"type": "toolCall", "id": call.id, "name": call.name, "arguments": call.arguments}))
            }
            _ => None,
        })
        .collect()
}

fn stop_reason_name(reason: StopReason) -> &'static str {
    match reason {
        StopReason::Stop | StopReason::Empty => "stop",
        StopReason::ToolUse => "toolUse",
        StopReason::MaxTokens => "length",
        StopReason::Aborted => "aborted",
        StopReason::Error => "error",
    }
}

#[async_trait]
impl HarnessModels for PiAiModels {
    fn get_model(&self, provider: &str, model_id: &str) -> Option<ModelInfo> {
        let model = self
            .models
            .get_model(&ProviderId::new(provider), model_id)?;
        Some(ModelInfo {
            provider: provider.to_owned(),
            id: model.id.clone(),
            api: serde_json::to_value(model.api)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default(),
            context_window: u64::from(model.context_window),
            max_tokens: u64::from(model.max_output_tokens),
        })
    }

    async fn stream(
        &self,
        model: &ModelInfo,
        messages: &[Value],
        options: &StreamOptions,
        on_partial: PartialSink<'_>,
    ) -> Result<Value> {
        let protocol_model = self
            .models
            .get_model(&ProviderId::new(model.provider.clone()), &model.id)
            .ok_or_else(|| {
                Error::msg(format!(
                    "Model {}/{} is not available",
                    model.provider, model.id
                ))
            })?
            .clone();
        let context = to_protocol_context(messages);
        let mut stream_options = pi_ai::SimpleStreamOptions::new();
        stream_options.session_id = options.session_id.clone();
        stream_options.max_tokens = options.max_tokens.map(|tokens| tokens as u32);
        stream_options.reasoning = options
            .reasoning
            .as_deref()
            .and_then(|level| level.parse().ok());
        let token = tokio_util::sync::CancellationToken::new();
        let _guard = token.clone().drop_guard();
        if let Some(signal) = &options.signal {
            let signal = signal.clone();
            let watcher = token.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = signal.wait() => watcher.cancel(),
                    _ = watcher.cancelled() => {}
                }
            });
        }
        stream_options.signal = Some(pi_ai::AbortSignal::native(token));
        let timestamp = (self.now)();
        let started = std::time::Instant::now();
        let assistant = |content: &[Content],
                         reason: &str,
                         usage: Option<Value>,
                         error: Option<String>,
                         finished: bool| {
            let mut message = json!({
                "role": "assistant",
                "content": content_to_json(content),
                "api": model.api,
                "provider": model.provider,
                "model": model.id,
                "usage": usage.unwrap_or_else(super::messages::zero_usage),
                "stopReason": reason,
                "timestamp": timestamp,
            });
            if finished {
                // Monotonic milliseconds from the request start, like `AssistantMessageEventStream`.
                message["durationMs"] = json!(started.elapsed().as_millis() as u64);
            }
            if let Some(error) = error {
                message["errorMessage"] = json!(error);
            }
            message
        };
        let mut stream = match self
            .stream_fn
            .stream_simple(&protocol_model, &context, &stream_options)
            .await
        {
            Ok(stream) => stream,
            Err(error) => {
                return Ok(assistant(
                    &[],
                    "error",
                    None,
                    Some(error.to_string()),
                    false,
                ))
            }
        };
        // The response so far, in arrival order: text, thinking, and tool-call blocks.
        let mut blocks: Vec<Content> = Vec::new();
        let mut call_slots: HashMap<u32, (usize, String)> = HashMap::new();
        while let Some(event) = stream.next().await {
            match event {
                Ok(AssistantMessageEvent::TextDelta { delta }) => {
                    match blocks.last_mut() {
                        Some(Content::Text(text)) => text.text.push_str(&delta),
                        _ => blocks.push(Content::text(delta)),
                    }
                    on_partial(&assistant(&blocks, "stop", None, None, false));
                }
                Ok(AssistantMessageEvent::ThinkingDelta { delta }) => {
                    match blocks.last_mut() {
                        Some(Content::Thinking(thinking)) => thinking.thinking.push_str(&delta),
                        _ => blocks.push(Content::thinking(delta, None)),
                    }
                    on_partial(&assistant(&blocks, "stop", None, None, false));
                }
                Ok(AssistantMessageEvent::ToolCallDelta {
                    index,
                    id,
                    name,
                    arguments_delta,
                }) => {
                    let (position, arguments) = call_slots.entry(index).or_insert_with(|| {
                        blocks.push(Content::ToolCall(pi_protocol::ToolCall {
                            id: String::new(),
                            name: String::new(),
                            arguments: json!({}),
                        }));
                        (blocks.len() - 1, String::new())
                    });
                    if let Some(delta) = arguments_delta {
                        arguments.push_str(&delta);
                    }
                    if let Some(Content::ToolCall(call)) = blocks.get_mut(*position) {
                        if let Some(id) = id {
                            call.id = id;
                        }
                        if let Some(name) = name {
                            call.name = name;
                        }
                        if let Ok(parsed) = serde_json::from_str::<Value>(arguments) {
                            call.arguments = parsed;
                        }
                    }
                    on_partial(&assistant(&blocks, "stop", None, None, false));
                }
                Ok(AssistantMessageEvent::Done {
                    content,
                    stop_reason,
                    usage,
                }) => {
                    let usage = serde_json::to_value(usage).ok();
                    return Ok(assistant(
                        &content,
                        stop_reason_name(stop_reason),
                        usage,
                        None,
                        true,
                    ));
                }
                Ok(AssistantMessageEvent::Aborted) => {
                    return Ok(assistant(&blocks, "aborted", None, None, true));
                }
                Ok(AssistantMessageEvent::Error { message }) => {
                    return Ok(assistant(&blocks, "error", None, Some(message), true));
                }
                Ok(_) => {}
                Err(error) => {
                    return Ok(assistant(
                        &blocks,
                        "error",
                        None,
                        Some(error.to_string()),
                        true,
                    ))
                }
            }
        }
        Ok(assistant(&blocks, "stop", None, None, true))
    }
}
