//! pi-messages provider — pi's own message protocol (the Radius gateway).
//!
//! Port of `packages/ai/src/api/pi-messages.ts`. The request is a single
//! `POST {baseUrl}/messages` carrying `{model, context, options}`; the
//! response is an SSE stream of serialized assistant-message events that
//! ends with a terminal `done` or `error` event. Unlike the other adapters
//! there is no provider-specific translation: the gateway does it, so the
//! context is sent in upstream's *transcript* shape (a leading `system`
//! message holding the prompt and `toolsAdded`, then `user` / `assistant` /
//! `toolResult` messages with camelCase fields) and the events are mapped
//! one-to-one onto [`AssistantMessageEvent`].
//!
//! | wire event                         | Rust event                                  |
//! |------------------------------------|---------------------------------------------|
//! | `start`                            | [`AssistantMessageEvent::Start`]            |
//! | `text_delta`                       | [`AssistantMessageEvent::TextDelta`]        |
//! | `thinking_delta`                   | [`AssistantMessageEvent::ThinkingDelta`]    |
//! | `toolcall_start` / `toolcall_delta`| [`AssistantMessageEvent::ToolCallDelta`]    |
//! | `done`                             | [`AssistantMessageEvent::Done`]             |
//! | `error` (`reason: error`)          | `Err(`[`StreamError::Malformed`]`)`         |
//! | `error` (`reason: aborted`)        | `Err(`[`StreamError::Aborted`]`)`           |
//!
//! # Deliberate differences from the TypeScript implementation
//!
//! * Text signatures (`contentSignature` on `text_end`) have no home in the
//!   Rust content model and are dropped; thinking signatures are kept.
//! * Assistant history is replayed without its original usage / ids
//!   (`usage` zeroed, `timestamp: 0`): the Rust `Message` does not carry them.
//! * `debug` mode (`?debug=1`) and the rewrite diagnostics are not exposed.

#![allow(missing_docs)]

use std::collections::BTreeMap;

use async_trait::async_trait;
use bytes::Bytes;
use pi_protocol::{
    AssistantMessageEvent, Content, Context, Model, Role, StopReason, TextContent, ThinkingContent,
    ToolCall, Usage,
};
use serde_json::{json, Value};

use crate::json_parse::parse_streaming_json;
use crate::stream::AssistantMessageEventStream;
use crate::types::{CacheRetention, SimpleStreamOptions, StreamError};
use crate::StreamFn;

/// Gateway base URL of the Radius catalog (models carry `…/v1`).
pub const DEFAULT_BASE_URL: &str = "https://radius.pi.dev/v1";

/// pi-messages provider.
#[derive(Debug, Clone)]
pub struct PiMessagesProvider {
    /// Bearer credential (API key or OAuth access token).
    pub api_key: String,
    /// Base URL; `/messages` is appended.
    pub base_url: String,
}

impl PiMessagesProvider {
    /// Provider for the default Radius gateway.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self::with_base_url(api_key, DEFAULT_BASE_URL)
    }

    /// Provider for any backend speaking pi-messages.
    pub fn with_base_url(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: base_url.into(),
        }
    }

    /// Build the `{model, context, options}` payload.
    pub fn build_payload(model: &Model, ctx: &Context, options: &SimpleStreamOptions) -> Value {
        // Backend defaults apply when unset; only the legacy env opt-in is mapped.
        let cache_retention = options.cache_retention.or_else(|| {
            (crate::utils::provider_env::get_provider_env_value(
                "PI_CACHE_RETENTION",
                options.env.as_ref(),
            )
            .as_deref()
                == Some("long"))
            .then_some(CacheRetention::Long)
        });
        json!({
            "model": model.id,
            "context": {"messages": transcript_messages(model, ctx)},
            "options": {
                "temperature": options.temperature,
                "maxTokens": options.max_tokens,
                "reasoning": options.reasoning.map(|level| level.as_str()),
                "cacheRetention": cache_retention,
                "sessionId": options.session_id,
                "toolChoice": options.tool_choice.map(|choice| choice.as_str()),
            },
        })
    }
}

fn text_block(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn image_block(image: &pi_protocol::ImageContent) -> Value {
    json!({"type": "image", "data": image.data, "mimeType": image.mime_type})
}

/// The transcript the gateway expects (upstream `normalizeContext`).
fn transcript_messages(model: &Model, ctx: &Context) -> Vec<Value> {
    let mut messages: Vec<Value> = Vec::with_capacity(ctx.messages.len() + 1);
    if !ctx.system_prompt.is_empty() || !ctx.tools.is_empty() {
        let mut system = json!({
            "role": "system",
            "content": ctx.system_prompt,
            "timestamp": 0,
        });
        if !ctx.tools.is_empty() {
            system["toolsAdded"] = Value::Array(
                ctx.tools
                    .iter()
                    .map(|tool| {
                        json!({
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": tool.parameters,
                        })
                    })
                    .collect(),
            );
        }
        messages.push(system);
    }
    // `toolResult` messages name their tool; Rust results only carry the id.
    let mut tool_names: BTreeMap<String, String> = BTreeMap::new();
    for message in &ctx.messages {
        match message.role {
            Role::System => {
                let text: Vec<&str> = message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        Content::Text(text) => Some(text.text.as_str()),
                        _ => None,
                    })
                    .collect();
                messages.push(json!({
                    "role": "system",
                    "content": text.join("\n\n"),
                    "timestamp": 0,
                }));
            }
            Role::User => {
                let content: Vec<Value> = message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        Content::Text(text) => Some(text_block(&text.text)),
                        Content::Image(image) => Some(image_block(image)),
                        _ => None,
                    })
                    .collect();
                messages.push(json!({"role": "user", "content": content, "timestamp": 0}));
            }
            Role::Assistant => {
                let mut has_tool_call = false;
                let content: Vec<Value> = message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        Content::Text(text) => Some(text_block(&text.text)),
                        Content::Thinking(thinking) => {
                            let mut value =
                                json!({"type": "thinking", "thinking": thinking.thinking});
                            if let Some(signature) = &thinking.signature {
                                value["thinkingSignature"] = json!(signature);
                            }
                            if thinking.redacted {
                                value["redacted"] = json!(true);
                            }
                            Some(value)
                        }
                        Content::ToolCall(call) => {
                            has_tool_call = true;
                            tool_names.insert(call.id.clone(), call.name.clone());
                            Some(json!({
                                "type": "toolCall",
                                "id": call.id,
                                "name": call.name,
                                "arguments": call.arguments,
                            }))
                        }
                        _ => None,
                    })
                    .collect();
                messages.push(json!({
                    "role": "assistant",
                    "content": content,
                    "api": model.api.api_id(),
                    "provider": model.provider.0,
                    "model": message.model.clone().unwrap_or_else(|| model.id.clone()),
                    "usage": serde_json::to_value(Usage::default()).unwrap_or(Value::Null),
                    "stopReason": if has_tool_call { "toolUse" } else { "stop" },
                    "timestamp": 0,
                }));
            }
            Role::Tool => {
                for block in &message.content {
                    let Content::ToolResult(result) = block else {
                        continue;
                    };
                    let mut content = Vec::new();
                    match &*result.content {
                        Content::Text(text) => content.push(text_block(&text.text)),
                        Content::Image(image) => content.push(image_block(image)),
                        other => content.push(text_block(
                            &serde_json::to_string(other).unwrap_or_default(),
                        )),
                    }
                    content.extend(result.images.iter().map(image_block));
                    messages.push(json!({
                        "role": "toolResult",
                        "toolCallId": result.tool_call_id,
                        "toolName": tool_names
                            .get(&result.tool_call_id)
                            .cloned()
                            .unwrap_or_default(),
                        "content": content,
                        "isError": result.is_error,
                        "timestamp": 0,
                    }));
                }
            }
        }
    }
    messages
}

/// Upstream `formatPiMessagesResponseError`: `{status} {reason}: {message} ({code})`.
fn format_response_error(status: u16, reason: &str, body: &str) -> String {
    let error = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|parsed| parsed.get("error").cloned())
        .filter(Value::is_object);
    let field = |name: &str| {
        error
            .as_ref()
            .and_then(|error| error.get(name))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let detail = field("message").unwrap_or_else(|| body.to_string());
    let code = field("code")
        .map(|code| format!(" ({code})"))
        .unwrap_or_default();
    format!("{status} {reason}: {detail}{code}")
}

#[async_trait]
impl StreamFn for PiMessagesProvider {
    async fn stream_simple(
        &self,
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        if self.api_key.is_empty() {
            return Err(StreamError::Malformed(format!(
                "No API key provided for provider \"{}\"",
                model.provider.0
            )));
        }
        let payload = Self::build_payload(model, ctx, options);

        #[cfg(not(target_arch = "wasm32"))]
        {
            use futures::TryStreamExt;

            let url = format!("{}/messages", self.base_url.trim_end_matches('/'));
            let request = crate::http::client_for(options)
                .post(&url)
                .bearer_auth(&self.api_key)
                .header("accept", "text/event-stream")
                .header("content-type", "application/json");
            let request = crate::http::with_attribution_headers(
                request,
                &model.provider.0,
                &self.base_url,
                options,
            );
            let request = crate::http::with_option_headers(request, &options.headers);
            let response = crate::http::send_json(request, &payload, model, options, false).await?;
            let status = response.status();
            if !status.is_success() {
                let hint = crate::retry::retry_hint_from_headers(response.headers());
                let reason = status.canonical_reason().unwrap_or_default().to_string();
                let body = response.text().await.unwrap_or_default();
                return Err(StreamError::provider_with_hint(
                    status.as_u16(),
                    crate::utils::error_body::truncate_provider_error_body(&format_response_error(
                        status.as_u16(),
                        &reason,
                        &body,
                    )),
                    hint,
                ));
            }
            let mapped = response.bytes_stream().map_err(StreamError::Transport);
            Ok(parse_sse(Box::pin(mapped), model.id.clone()))
        }

        #[cfg(target_arch = "wasm32")]
        {
            let _ = payload;
            Err(StreamError::Malformed(
                "PiMessagesProvider is not implemented for wasm32-unknown-unknown".into(),
            ))
        }
    }
}

/// Parse a pi-messages SSE byte stream into an
/// [`AssistantMessageEventStream`].
pub fn parse_sse(
    bytes: impl futures::Stream<Item = Result<Bytes, StreamError>> + Send + 'static,
    model_id: String,
) -> AssistantMessageEventStream {
    Box::pin(PiMessagesStream {
        model_id,
        inner: Box::pin(bytes),
        buffer: String::new(),
        pending: std::collections::VecDeque::new(),
        finished: false,
        state: State::default(),
    })
}

/// One content block being assembled, by `contentIndex`.
enum Block {
    Text(String),
    Thinking {
        thinking: String,
        signature: Option<String>,
        redacted: bool,
    },
    Tool {
        id: String,
        name: String,
        json: String,
        done: Option<Value>,
    },
}

#[derive(Default)]
struct State {
    blocks: BTreeMap<u64, Block>,
}

impl State {
    fn content(&self) -> Vec<Content> {
        self.blocks
            .values()
            .map(|block| match block {
                Block::Text(text) => Content::Text(TextContent { text: text.clone() }),
                Block::Thinking {
                    thinking,
                    signature,
                    redacted,
                } => Content::Thinking(ThinkingContent {
                    thinking: thinking.clone(),
                    signature: signature.clone(),
                    redacted: *redacted,
                }),
                Block::Tool {
                    id,
                    name,
                    json,
                    done,
                } => {
                    let call = done.as_ref();
                    Content::ToolCall(ToolCall {
                        id: call
                            .and_then(|c| c.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or(id)
                            .to_string(),
                        name: call
                            .and_then(|c| c.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or(name)
                            .to_string(),
                        arguments: call
                            .and_then(|c| c.get("arguments"))
                            .cloned()
                            .unwrap_or_else(|| parse_streaming_json(Some(json))),
                    })
                }
            })
            .collect()
    }
}

struct PiMessagesStream {
    model_id: String,
    inner: std::pin::Pin<Box<dyn futures::Stream<Item = Result<Bytes, StreamError>> + Send>>,
    buffer: String,
    pending: std::collections::VecDeque<Result<AssistantMessageEvent, StreamError>>,
    finished: bool,
    state: State,
}

impl PiMessagesStream {
    /// Split complete `\n\n`-terminated frames out of the buffer.
    fn drain_frames(&mut self, at_eof: bool) {
        self.buffer = self.buffer.replace("\r\n", "\n");
        while let Some(split) = self.buffer.find("\n\n") {
            let frame: String = self.buffer.drain(..split + 2).collect();
            self.handle_frame(frame.trim_end());
        }
        if at_eof && !self.buffer.trim().is_empty() {
            let frame = std::mem::take(&mut self.buffer);
            self.handle_frame(frame.trim_end());
        }
    }

    fn handle_frame(&mut self, frame: &str) {
        let data = frame
            .lines()
            .find_map(|line| line.strip_prefix("data:"))
            .map(str::trim);
        let Some(data) = data.filter(|data| !data.is_empty() && *data != "[DONE]") else {
            return;
        };
        match serde_json::from_str::<Value>(data) {
            Ok(event) => self.handle_event(&event),
            Err(error) => {
                self.pending.push_back(Err(StreamError::Malformed(format!(
                    "pi-messages SSE JSON: {error}: {data}"
                ))));
                self.finished = true;
            }
        }
    }

    fn handle_event(&mut self, event: &Value) {
        let index = event
            .get("contentIndex")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let text = |key: &str| event.get(key).and_then(Value::as_str).unwrap_or_default();
        match text("type") {
            "start" => self.pending.push_back(Ok(AssistantMessageEvent::Start {
                model: self.model_id.clone(),
            })),
            "text_start" => {
                self.state.blocks.insert(index, Block::Text(String::new()));
            }
            "text_delta" => {
                if let Some(Block::Text(buffer)) = self.state.blocks.get_mut(&index) {
                    buffer.push_str(text("delta"));
                }
                self.pending.push_back(Ok(AssistantMessageEvent::TextDelta {
                    delta: text("delta").to_string(),
                }));
            }
            "text_end" => {
                self.state
                    .blocks
                    .insert(index, Block::Text(text("content").to_string()));
            }
            "thinking_start" => {
                self.state.blocks.insert(
                    index,
                    Block::Thinking {
                        thinking: String::new(),
                        signature: None,
                        redacted: false,
                    },
                );
            }
            "thinking_delta" => {
                if let Some(Block::Thinking { thinking, .. }) = self.state.blocks.get_mut(&index) {
                    thinking.push_str(text("delta"));
                }
                self.pending
                    .push_back(Ok(AssistantMessageEvent::ThinkingDelta {
                        delta: text("delta").to_string(),
                    }));
            }
            "thinking_end" => {
                self.state.blocks.insert(
                    index,
                    Block::Thinking {
                        thinking: text("content").to_string(),
                        signature: event
                            .get("contentSignature")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        redacted: event
                            .get("redacted")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    },
                );
            }
            "toolcall_start" => {
                let id = text("id").to_string();
                let name = text("toolName").to_string();
                self.state.blocks.insert(
                    index,
                    Block::Tool {
                        id: id.clone(),
                        name: name.clone(),
                        json: String::new(),
                        done: None,
                    },
                );
                self.pending
                    .push_back(Ok(AssistantMessageEvent::ToolCallDelta {
                        index: index as u32,
                        id: Some(id),
                        name: Some(name),
                        arguments_delta: None,
                    }));
            }
            "toolcall_delta" => {
                if let Some(Block::Tool { json, .. }) = self.state.blocks.get_mut(&index) {
                    json.push_str(text("delta"));
                }
                self.pending
                    .push_back(Ok(AssistantMessageEvent::ToolCallDelta {
                        index: index as u32,
                        id: None,
                        name: None,
                        arguments_delta: Some(text("delta").to_string()),
                    }));
            }
            "toolcall_end" => {
                if let (Some(Block::Tool { done, .. }), Some(call)) =
                    (self.state.blocks.get_mut(&index), event.get("toolCall"))
                {
                    *done = Some(call.clone());
                }
            }
            "done" => {
                let stop_reason = match text("reason") {
                    "length" => StopReason::MaxTokens,
                    "toolUse" => StopReason::ToolUse,
                    _ => StopReason::Stop,
                };
                let usage = event
                    .get("usage")
                    .and_then(|usage| serde_json::from_value::<Usage>(usage.clone()).ok())
                    .unwrap_or_default();
                self.pending.push_back(Ok(AssistantMessageEvent::Done {
                    content: self.state.content(),
                    stop_reason,
                    usage,
                }));
                self.finished = true;
            }
            "error" => {
                let error = if text("reason") == "aborted" {
                    StreamError::Aborted
                } else {
                    StreamError::Malformed(
                        event
                            .get("errorMessage")
                            .and_then(Value::as_str)
                            .unwrap_or("pi-messages backend reported an error")
                            .to_string(),
                    )
                };
                self.pending.push_back(Err(error));
                self.finished = true;
            }
            _ => {}
        }
    }
}

impl futures::Stream for PiMessagesStream {
    type Item = Result<AssistantMessageEvent, StreamError>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::task::Poll;
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Poll::Ready(Some(event));
            }
            if self.finished {
                return Poll::Ready(None);
            }
            match self.inner.as_mut().poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(Ok(chunk))) => {
                    let text = String::from_utf8_lossy(&chunk).into_owned();
                    self.buffer.push_str(&text);
                    self.drain_frames(false);
                }
                Poll::Ready(Some(Err(error))) => {
                    self.finished = true;
                    return Poll::Ready(Some(Err(error)));
                }
                Poll::Ready(None) => {
                    self.drain_frames(true);
                    if !self.finished {
                        // Upstream: the stream must end with a terminal event.
                        self.pending.push_back(Err(StreamError::Malformed(
                            "pi-messages stream ended without a terminal event".to_string(),
                        )));
                    }
                    self.finished = true;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{stream, StreamExt};
    use pi_protocol::ProviderId;

    fn model() -> Model {
        Model {
            provider: ProviderId::new("radius"),
            id: "balanced".to_string(),
            api: pi_protocol::Api::PiMessages,
            label: None,
            context_window: 0,
            max_output_tokens: 0,
        }
    }

    async fn replay(frames: &[&str]) -> Vec<Result<AssistantMessageEvent, StreamError>> {
        let chunks: Vec<Result<Bytes, StreamError>> = frames
            .iter()
            .map(|frame| Ok(Bytes::from(format!("data: {frame}\n\n"))))
            .collect();
        parse_sse(stream::iter(chunks), "balanced".to_string())
            .collect()
            .await
    }

    #[test]
    fn payload_carries_a_transcript_with_a_leading_system_message() {
        let ctx = Context::new("be brief");
        let payload = PiMessagesProvider::build_payload(
            &model(),
            &ctx,
            &SimpleStreamOptions {
                temperature: Some(0.5),
                ..Default::default()
            },
        );
        assert_eq!(payload["model"], "balanced");
        assert_eq!(payload["context"]["messages"][0]["role"], "system");
        assert_eq!(payload["context"]["messages"][0]["content"], "be brief");
        assert_eq!(payload["options"]["temperature"], 0.5);
    }

    #[test]
    fn error_bodies_are_formatted_like_upstream() {
        assert_eq!(
            format_response_error(
                429,
                "Too Many Requests",
                r#"{"error":{"message":"slow down","code":"rate_limited"}}"#
            ),
            "429 Too Many Requests: slow down (rate_limited)"
        );
        assert_eq!(
            format_response_error(502, "Bad Gateway", "oops"),
            "502 Bad Gateway: oops"
        );
    }

    #[tokio::test]
    async fn text_and_done_events_are_mapped() {
        let events = replay(&[
            r#"{"type":"start"}"#,
            r#"{"type":"text_start","contentIndex":0}"#,
            r#"{"type":"text_delta","contentIndex":0,"delta":"hi"}"#,
            r#"{"type":"text_end","contentIndex":0,"content":"hi"}"#,
            r#"{"type":"done","reason":"stop","usage":{"input":1,"output":2,"cacheRead":0,"cacheWrite":0,"totalTokens":3,"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}}}"#,
        ])
        .await;
        assert!(matches!(events[0], Ok(AssistantMessageEvent::Start { .. })));
        assert!(matches!(
            &events[1],
            Ok(AssistantMessageEvent::TextDelta { delta }) if delta == "hi"
        ));
        match events.last() {
            Some(Ok(AssistantMessageEvent::Done {
                content,
                stop_reason,
                usage,
            })) => {
                assert_eq!(*stop_reason, StopReason::Stop);
                assert_eq!(usage.output, 2);
                assert_eq!(content, &vec![Content::text("hi")]);
            }
            other => panic!("expected done, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn tool_calls_use_the_final_toolcall_end_payload() {
        let events = replay(&[
            r#"{"type":"toolcall_start","contentIndex":0,"id":"c1","toolName":"read"}"#,
            r#"{"type":"toolcall_delta","contentIndex":0,"delta":"{\"path\":"}"#,
            r#"{"type":"toolcall_end","contentIndex":0,"toolCall":{"type":"toolCall","id":"c1","name":"read","arguments":{"path":"a"}}}"#,
            r#"{"type":"done","reason":"toolUse","usage":{}}"#,
        ])
        .await;
        match events.last() {
            Some(Ok(AssistantMessageEvent::Done {
                content,
                stop_reason,
                ..
            })) => {
                assert_eq!(*stop_reason, StopReason::ToolUse);
                match &content[0] {
                    Content::ToolCall(call) => assert_eq!(call.arguments["path"], "a"),
                    other => panic!("expected tool call, got {other:?}"),
                }
            }
            other => panic!("expected done, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn error_event_and_missing_terminal_event_fail() {
        let events =
            replay(&[r#"{"type":"error","reason":"error","errorMessage":"boom","usage":{}}"#])
                .await;
        assert!(matches!(&events[0], Err(StreamError::Malformed(m)) if m == "boom"));
        let events = replay(&[r#"{"type":"start"}"#]).await;
        assert!(matches!(
            events.last(),
            Some(Err(StreamError::Malformed(_)))
        ));
    }
}
