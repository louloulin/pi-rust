//! Cohere v2 Chat provider: `POST {base_url}/v2/chat` with `stream: true` and
//! `data: {...}` Server-Sent Events.
//!
//! Upstream v1.3.0 has no Cohere adapter (there is no `cohere-v2` api in its
//! `KnownApi` union); the Rust `Api::CohereV2` family existed without one, so
//! models registered with `"api": "cohere-v2"` in `models.json` could not
//! stream. This adapter follows Cohere's public v2 chat API.
//!
//! # Event mapping
//!
//! | Cohere stream event | Rust event |
//! | --- | --- |
//! | `message-start` | [`AssistantMessageEvent::Start`] |
//! | `content-delta` (`text`) | [`AssistantMessageEvent::TextDelta`] |
//! | `content-delta` (`thinking`) | [`AssistantMessageEvent::ThinkingDelta`] |
//! | `tool-plan-delta` | [`AssistantMessageEvent::TextDelta`] (the model's stated plan) |
//! | `tool-call-start` / `tool-call-delta` | [`AssistantMessageEvent::ToolCallDelta`] |
//! | `message-end` | [`AssistantMessageEvent::Done`] |
//!
//! `finish_reason`: `COMPLETE` / `STOP_SEQUENCE` map to `Stop`, `MAX_TOKENS` to
//! `MaxTokens`, `TOOL_CALL` to `ToolUse`; anything else (`ERROR`, `TIMEOUT`)
//! is an error.
//!
//! # Deliberate differences
//!
//! * `usage` prefers the `tokens` counts and falls back to `billed_units`.
//! * Thinking replay: `{"type":"thinking"}` content blocks are sent back for
//!   thinking blocks from the same model; `pi_ai::transform` drops the rest.
//! * Native targets only: the wasm build has no HTTP client and reports that
//!   from every call. [`parse_sse`] is target-agnostic.

#![allow(missing_docs)]

use async_trait::async_trait;
use bytes::Bytes;
use futures::Stream;
use pi_protocol::{
    AssistantMessageEvent, Content, Context, Message, Model, Role, StopReason, ToolCall, Usage,
};
use serde_json::{json, Map, Value};

use crate::json_parse::{parse_streaming_json, parse_value_with_repair};
use crate::stream::AssistantMessageEventStream;
use crate::types::{SimpleStreamOptions, StreamError};
#[cfg(not(target_arch = "wasm32"))]
use crate::utils::error_body::truncate_provider_error_body;
use crate::StreamFn;

/// Default base URL; `/v2/chat` is appended.
pub const DEFAULT_BASE_URL: &str = "https://api.cohere.com";

/// Cohere v2 Chat provider.
#[derive(Debug, Clone)]
pub struct CohereV2Provider {
    /// Bearer token.
    pub api_key: String,
    /// Base URL with no `/v2` suffix.
    pub base_url: String,
}

impl CohereV2Provider {
    /// Provider for the production Cohere API.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self::with_base_url(api_key, DEFAULT_BASE_URL)
    }

    /// Provider for a custom base URL (a gateway or test server).
    pub fn with_base_url(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: base_url.into(),
        }
    }

    /// `{base_url}/v2/chat`, trailing slashes collapsed.
    pub fn build_url(&self) -> String {
        let base = self.base_url.trim().trim_end_matches('/');
        let base = if base.is_empty() {
            DEFAULT_BASE_URL
        } else {
            base
        };
        // A base URL that already names the version is not doubled.
        let base = base.strip_suffix("/v2").unwrap_or(base);
        format!("{base}/v2/chat")
    }

    /// Build the streaming request body.
    pub fn build_request(
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) -> Result<Value, StreamError> {
        let meta = crate::model_meta::model_meta(model);
        let transformed = crate::transform::transform_messages(&ctx.messages, model, &meta, None);
        let mut messages = Vec::with_capacity(transformed.len() + 1);
        if !ctx.system_prompt.is_empty() {
            messages.push(json!({"role": "system", "content": ctx.system_prompt}));
        }
        for message in &transformed {
            if let Some(wire) = wire_message(message) {
                messages.push(wire);
            }
        }
        let mut body = Map::new();
        body.insert("model".into(), json!(model.id));
        body.insert("stream".into(), json!(true));
        body.insert("messages".into(), Value::Array(messages));
        if !ctx.tools.is_empty() {
            body.insert(
                "tools".into(),
                Value::Array(
                    ctx.tools
                        .iter()
                        .map(|tool| {
                            json!({
                                "type": "function",
                                "function": {
                                    "name": tool.name,
                                    "description": tool.description,
                                    "parameters": tool.parameters,
                                },
                            })
                        })
                        .collect(),
                ),
            );
        }
        if let Some(temperature) = options.temperature {
            body.insert("temperature".into(), json!(temperature));
        }
        if let Some(max_tokens) = options.max_tokens {
            body.insert("max_tokens".into(), json!(max_tokens));
        }
        // Reasoning models: `thinking: {type, token_budget}`. Levels map to
        // the shared budgets; "off" is explicit so a model that thinks by
        // default stops.
        if meta.reasoning == Some(true) {
            let thinking = match crate::reasoning::clamped_level(&meta, options) {
                Some(level) => {
                    let budget = crate::reasoning::thinking_budget_for_level(
                        level,
                        options.thinking_budgets.as_ref(),
                    );
                    json!({"type": "enabled", "token_budget": budget})
                }
                None => json!({"type": "disabled"}),
            };
            body.insert("thinking".into(), thinking);
        }
        if let Some(choice) = options.tool_choice {
            // Cohere spells "no tool calls" as `NONE`; "auto" is its default.
            if choice == crate::types::ToolChoice::None {
                body.insert("tool_choice".into(), json!("NONE"));
            }
        }
        Ok(Value::Object(body))
    }
}

fn text_of(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            Content::Text(text) if !text.text.is_empty() => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

fn wire_message(message: &Message) -> Option<Value> {
    match message.role {
        Role::System => {
            let text = text_of(&message.content);
            (!text.trim().is_empty()).then(|| json!({"role": "system", "content": text}))
        }
        Role::User => {
            let has_image = message
                .content
                .iter()
                .any(|block| matches!(block, Content::Image(_)));
            if !has_image {
                let text = text_of(&message.content);
                return (!text.is_empty()).then(|| json!({"role": "user", "content": text}));
            }
            let parts: Vec<Value> = message
                .content
                .iter()
                .filter_map(|block| match block {
                    Content::Text(text) if !text.text.is_empty() => {
                        Some(json!({"type": "text", "text": text.text}))
                    }
                    Content::Image(image) => Some(json!({
                        "type": "image_url",
                        "image_url": {"url": format!("data:{};base64,{}", image.mime_type, image.data)},
                    })),
                    _ => None,
                })
                .collect();
            Some(json!({"role": "user", "content": parts}))
        }
        Role::Assistant => {
            let content: Vec<Value> = message
                .content
                .iter()
                .filter_map(|block| match block {
                    Content::Text(text) if !text.text.trim().is_empty() => {
                        Some(json!({"type": "text", "text": text.text}))
                    }
                    Content::Thinking(thinking)
                        if !thinking.redacted && !thinking.thinking.trim().is_empty() =>
                    {
                        Some(json!({"type": "thinking", "thinking": thinking.thinking}))
                    }
                    _ => None,
                })
                .collect();
            let tool_calls: Vec<Value> = message
                .content
                .iter()
                .filter_map(|block| match block {
                    Content::ToolCall(call) => Some(json!({
                        "id": call.id,
                        "type": "function",
                        "function": {
                            "name": call.name,
                            "arguments": call.arguments.to_string(),
                        },
                    })),
                    _ => None,
                })
                .collect();
            if content.is_empty() && tool_calls.is_empty() {
                return None;
            }
            let mut wire = Map::new();
            wire.insert("role".into(), json!("assistant"));
            if !content.is_empty() {
                wire.insert("content".into(), Value::Array(content));
            }
            if !tool_calls.is_empty() {
                wire.insert("tool_calls".into(), Value::Array(tool_calls));
            }
            Some(Value::Object(wire))
        }
        Role::Tool => {
            let result = message.content.iter().find_map(|block| match block {
                Content::ToolResult(result) => Some(result),
                _ => None,
            })?;
            let (text, has_image) = match &*result.content {
                Content::Text(text) => (text.text.clone(), false),
                Content::Image(_) => (String::new(), true),
                other => (serde_json::to_string(other).unwrap_or_default(), false),
            };
            let trimmed = text.trim();
            let prefix = if result.is_error { "[tool error] " } else { "" };
            let text = if !trimmed.is_empty() {
                format!("{prefix}{trimmed}")
            } else if has_image {
                format!("{prefix}(image result omitted)")
            } else {
                format!("{prefix}(no tool output)")
            };
            Some(json!({
                "role": "tool",
                "tool_call_id": result.tool_call_id,
                "content": text,
            }))
        }
    }
}

#[async_trait]
impl StreamFn for CohereV2Provider {
    async fn stream_simple(
        &self,
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let body = Self::build_request(model, ctx, options)?;

        #[cfg(not(target_arch = "wasm32"))]
        {
            use futures::TryStreamExt;

            let request = crate::http::client_for(options)
                .post(self.build_url())
                .bearer_auth(&self.api_key)
                .header("accept", "text/event-stream");
            let request = crate::http::with_attribution_headers(
                request,
                &model.provider.0,
                &self.base_url,
                options,
            );
            let request = crate::http::with_option_headers(request, &options.headers);
            let response = crate::http::send_json(request, &body, model, options, false).await?;
            let status = response.status();
            if !status.is_success() {
                let hint = crate::retry::retry_hint_from_headers(response.headers());
                let text = response.text().await.unwrap_or_default();
                return Err(StreamError::provider_with_hint(
                    status.as_u16(),
                    truncate_provider_error_body(&text),
                    hint,
                ));
            }
            let mapped = response.bytes_stream().map_err(StreamError::Transport);
            Ok(parse_sse(Box::pin(mapped), model.id.clone()))
        }

        #[cfg(target_arch = "wasm32")]
        {
            let _ = body;
            Err(StreamError::Malformed(
                "CohereV2Provider is not implemented for wasm32-unknown-unknown".into(),
            ))
        }
    }
}

/// Parse a Cohere v2 SSE byte stream into assistant events.
pub fn parse_sse(
    bytes: impl Stream<Item = Result<Bytes, StreamError>> + Send + 'static,
    model_id: String,
) -> AssistantMessageEventStream {
    Box::pin(CohereSseStream {
        inner: Box::pin(bytes),
        buffer: Vec::new(),
        pending: std::collections::VecDeque::new(),
        finished: false,
        started: false,
        model_id,
        state: State::default(),
    })
}

#[derive(Default)]
struct State {
    /// Text and thinking blocks by Cohere content index, in first-seen order.
    blocks: Vec<(usize, Content)>,
    tool_calls: Vec<PendingCall>,
    usage: Usage,
}

struct PendingCall {
    index: usize,
    id: String,
    name: String,
    arguments: String,
}

struct CohereSseStream {
    inner: std::pin::Pin<Box<dyn Stream<Item = Result<Bytes, StreamError>> + Send>>,
    buffer: Vec<u8>,
    pending: std::collections::VecDeque<Result<AssistantMessageEvent, StreamError>>,
    finished: bool,
    started: bool,
    model_id: String,
    state: State,
}

impl CohereSseStream {
    fn ensure_started(&mut self) {
        if !self.started {
            self.started = true;
            self.pending.push_back(Ok(AssistantMessageEvent::Start {
                model: self.model_id.clone(),
            }));
        }
    }

    /// Complete SSE events (`\n\n`-terminated) are decoded; `data:` lines
    /// are joined, everything else ignored.
    fn feed(&mut self, bytes: &Bytes) -> Result<(), StreamError> {
        self.buffer.extend_from_slice(bytes);
        loop {
            let text = String::from_utf8_lossy(&self.buffer).replace("\r\n", "\n");
            let Some(end) = text.find("\n\n") else {
                break;
            };
            let block = text[..end].to_string();
            let consumed = text[..end + 2].len();
            // `replace` can only have shortened the text; rebuild the buffer
            // from the normalized remainder.
            self.buffer = text[consumed..].as_bytes().to_vec();
            let data: Vec<&str> = block
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .map(|line| line.strip_prefix(' ').unwrap_or(line))
                .collect();
            if data.is_empty() {
                continue;
            }
            let payload = data.join("\n");
            let payload = payload.trim();
            if payload.is_empty() || payload == "[DONE]" {
                continue;
            }
            self.handle_event(payload)?;
        }
        Ok(())
    }

    fn block_mut(&mut self, index: usize, fresh: impl FnOnce() -> Content) -> &mut Content {
        let position = match self.state.blocks.iter().position(|(i, _)| *i == index) {
            Some(position) => position,
            None => {
                self.state.blocks.push((index, fresh()));
                self.state.blocks.len() - 1
            }
        };
        &mut self.state.blocks[position].1
    }

    fn handle_event(&mut self, data: &str) -> Result<(), StreamError> {
        let event: Value = serde_json::from_str(data)
            .map_err(|error| StreamError::Malformed(format!("cohere SSE JSON: {error}: {data}")))?;
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let index = event.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        let message = event.pointer("/delta/message");
        match kind {
            "message-start" => self.ensure_started(),
            "content-start" => {
                self.ensure_started();
                let content = message.and_then(|m| m.get("content"));
                if content.and_then(|c| c.get("type")).and_then(Value::as_str) == Some("thinking") {
                    self.block_mut(index, || Content::thinking("", None));
                } else {
                    self.block_mut(index, || Content::text(""));
                }
            }
            "content-delta" => {
                self.ensure_started();
                let content = message.and_then(|m| m.get("content"));
                if let Some(thinking) = content
                    .and_then(|c| c.get("thinking"))
                    .and_then(Value::as_str)
                {
                    if let Content::Thinking(block) =
                        self.block_mut(index, || Content::thinking("", None))
                    {
                        block.thinking.push_str(thinking);
                    }
                    self.pending
                        .push_back(Ok(AssistantMessageEvent::ThinkingDelta {
                            delta: thinking.to_string(),
                        }));
                } else if let Some(text) =
                    content.and_then(|c| c.get("text")).and_then(Value::as_str)
                {
                    if let Content::Text(block) = self.block_mut(index, || Content::text("")) {
                        block.text.push_str(text);
                    }
                    self.pending.push_back(Ok(AssistantMessageEvent::TextDelta {
                        delta: text.to_string(),
                    }));
                }
            }
            "tool-plan-delta" => {
                self.ensure_started();
                if let Some(plan) = message
                    .and_then(|m| m.get("tool_plan"))
                    .and_then(Value::as_str)
                {
                    // The plan precedes the calls; keep it as its own block.
                    if let Content::Text(block) = self.block_mut(usize::MAX, || Content::text("")) {
                        block.text.push_str(plan);
                    }
                    self.pending.push_back(Ok(AssistantMessageEvent::TextDelta {
                        delta: plan.to_string(),
                    }));
                }
            }
            "tool-call-start" => {
                self.ensure_started();
                let call = message.and_then(|m| m.get("tool_calls"));
                let id = call
                    .and_then(|c| c.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let name = call
                    .and_then(|c| c.pointer("/function/name"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let arguments = call
                    .and_then(|c| c.pointer("/function/arguments"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                self.state.tool_calls.push(PendingCall {
                    index,
                    id: id.clone(),
                    name: name.clone(),
                    arguments: arguments.clone(),
                });
                self.pending
                    .push_back(Ok(AssistantMessageEvent::ToolCallDelta {
                        index: index as u32,
                        id: Some(id).filter(|id| !id.is_empty()),
                        name: Some(name).filter(|name| !name.is_empty()),
                        arguments_delta: Some(arguments).filter(|a| !a.is_empty()),
                    }));
            }
            "tool-call-delta" => {
                self.ensure_started();
                let fragment = message
                    .and_then(|m| m.pointer("/tool_calls/function/arguments"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(call) = self
                    .state
                    .tool_calls
                    .iter_mut()
                    .rev()
                    .find(|c| c.index == index)
                {
                    call.arguments.push_str(fragment);
                }
                if !fragment.is_empty() {
                    self.pending
                        .push_back(Ok(AssistantMessageEvent::ToolCallDelta {
                            index: index as u32,
                            id: None,
                            name: None,
                            arguments_delta: Some(fragment.to_string()),
                        }));
                }
            }
            "message-end" => {
                self.ensure_started();
                let delta = event.get("delta");
                if let Some(usage) = delta.and_then(|d| d.get("usage")) {
                    let counts = |key: &str, field: &str| {
                        usage
                            .pointer(&format!("/{key}/{field}"))
                            .and_then(Value::as_f64)
                            .map(|n| n.max(0.0) as u32)
                    };
                    let input = counts("tokens", "input_tokens")
                        .or_else(|| counts("billed_units", "input_tokens"))
                        .unwrap_or(0);
                    let output = counts("tokens", "output_tokens")
                        .or_else(|| counts("billed_units", "output_tokens"))
                        .unwrap_or(0);
                    self.state.usage = Usage {
                        input,
                        output,
                        total: input + output,
                        ..Usage::default()
                    };
                }
                let reason = delta
                    .and_then(|d| d.get("finish_reason"))
                    .and_then(Value::as_str)
                    .unwrap_or("COMPLETE");
                self.finish(Some(reason));
            }
            "error" => {
                let message = event
                    .get("error")
                    .or_else(|| event.get("message"))
                    .and_then(|m| {
                        m.as_str()
                            .map(str::to_string)
                            .or_else(|| Some(m.to_string()))
                    })
                    .unwrap_or_else(|| "Cohere stream error".to_string());
                self.ensure_started();
                self.pending
                    .push_back(Ok(AssistantMessageEvent::Error { message }));
                self.finish(Some("ERROR"));
            }
            _ => {}
        }
        Ok(())
    }

    fn content(&self) -> Vec<Content> {
        let mut blocks: Vec<&(usize, Content)> = self.state.blocks.iter().collect();
        // The tool plan sorts first (`usize::MAX` would sort last, so pull
        // it out), then blocks in index order.
        let plan = blocks.iter().position(|(i, _)| *i == usize::MAX);
        let plan_block = plan.map(|position| blocks.remove(position));
        blocks.sort_by_key(|(i, _)| *i);
        let mut content: Vec<Content> = Vec::new();
        content.extend(plan_block.map(|(_, block)| block.clone()));
        content.extend(blocks.into_iter().map(|(_, block)| block.clone()));
        content.retain(|block| match block {
            Content::Text(text) => !text.text.is_empty(),
            Content::Thinking(thinking) => !thinking.thinking.is_empty(),
            _ => true,
        });
        for call in &self.state.tool_calls {
            let arguments = parse_value_with_repair(&call.arguments)
                .unwrap_or_else(|_| parse_streaming_json(Some(&call.arguments)));
            content.push(Content::ToolCall(ToolCall {
                id: call.id.clone(),
                name: call.name.clone(),
                arguments,
            }));
        }
        content
    }

    fn finish(&mut self, reason: Option<&str>) {
        if self.finished {
            return;
        }
        self.finished = true;
        let stop_reason = match reason {
            Some("COMPLETE") | Some("STOP_SEQUENCE") => StopReason::Stop,
            Some("MAX_TOKENS") => StopReason::MaxTokens,
            Some("TOOL_CALL") => StopReason::ToolUse,
            Some(_) => StopReason::Error,
            None if !self.state.tool_calls.is_empty() => StopReason::ToolUse,
            None => StopReason::Stop,
        };
        if stop_reason == StopReason::Error
            && !matches!(
                self.pending.back(),
                Some(Ok(AssistantMessageEvent::Error { .. }))
            )
        {
            self.pending.push_back(Ok(AssistantMessageEvent::Error {
                message: format!("Provider stopped with: {}", reason.unwrap_or("error")),
            }));
        }
        let content = self.content();
        self.pending.push_back(Ok(AssistantMessageEvent::Done {
            content,
            stop_reason,
            usage: self.state.usage,
        }));
    }
}

impl Stream for CohereSseStream {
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
                Poll::Ready(Some(Ok(bytes))) => {
                    if let Err(error) = self.feed(&bytes) {
                        self.finished = true;
                        return Poll::Ready(Some(Err(error)));
                    }
                }
                Poll::Ready(Some(Err(error))) => {
                    self.finished = true;
                    return Poll::Ready(Some(Err(error)));
                }
                Poll::Ready(None) => {
                    // EOF without `message-end`: close with what arrived.
                    self.ensure_started();
                    self.finish(None);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use pi_protocol::{Api, ProviderId, TextContent, ToolResult};

    fn model() -> Model {
        Model {
            provider: ProviderId::new("cohere"),
            id: "command-a-03-2025".into(),
            api: Api::CohereV2,
            label: None,
            context_window: 256_000,
            max_output_tokens: 8192,
        }
    }

    fn run(chunks: &[&str]) -> Vec<AssistantMessageEvent> {
        let bytes: Vec<Result<Bytes, StreamError>> = chunks
            .iter()
            .map(|chunk| Ok(Bytes::from(chunk.to_string())))
            .collect();
        let stream = parse_sse(futures::stream::iter(bytes), "command-a-03-2025".into());
        futures::executor::block_on(stream.map(|event| event.unwrap()).collect())
    }

    #[test]
    fn url_is_versioned_once() {
        assert_eq!(
            CohereV2Provider::new("k").build_url(),
            "https://api.cohere.com/v2/chat"
        );
        assert_eq!(
            CohereV2Provider::with_base_url("k", "https://gw.test/v2/").build_url(),
            "https://gw.test/v2/chat"
        );
    }

    #[test]
    fn request_carries_messages_tools_and_results() {
        let mut ctx = Context::new("be brief");
        ctx.messages.push(Message {
            role: Role::User,
            content: vec![Content::text("hi")],
            model: None,
        });
        ctx.messages.push(Message {
            role: Role::Assistant,
            content: vec![
                Content::text("calling"),
                Content::ToolCall(ToolCall {
                    id: "c1".into(),
                    name: "read".into(),
                    arguments: json!({"path": "a"}),
                }),
            ],
            model: Some("command-a-03-2025".into()),
        });
        ctx.messages.push(Message {
            role: Role::Tool,
            content: vec![Content::ToolResult(ToolResult {
                tool_call_id: "c1".into(),
                content: Box::new(Content::Text(TextContent {
                    text: "file".into(),
                })),
                ..ToolResult::default()
            })],
            model: None,
        });
        ctx.tools.push(pi_protocol::ToolDefinition {
            name: "read".into(),
            label: "Read".into(),
            description: "read a file".into(),
            parameters: json!({"type": "object"}),
            metadata: None,
        });
        let body = CohereV2Provider::build_request(&model(), &ctx, &SimpleStreamOptions::default())
            .unwrap();
        assert_eq!(body["stream"], true);
        assert_eq!(
            body["messages"][0],
            json!({"role": "system", "content": "be brief"})
        );
        assert_eq!(
            body["messages"][1],
            json!({"role": "user", "content": "hi"})
        );
        assert_eq!(
            body["messages"][2]["tool_calls"][0]["function"]["name"],
            "read"
        );
        assert_eq!(
            body["messages"][2]["tool_calls"][0]["function"]["arguments"],
            "{\"path\":\"a\"}"
        );
        assert_eq!(
            body["messages"][3],
            json!({"role": "tool", "tool_call_id": "c1", "content": "file"})
        );
        assert_eq!(body["tools"][0]["function"]["name"], "read");
    }

    #[test]
    fn text_thinking_and_usage_stream() {
        let events = run(&[
            "event: message-start\ndata: {\"type\":\"message-start\",\"delta\":{\"message\":{\"role\":\"assistant\"}}}\n\n",
            "data: {\"type\":\"content-start\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"type\":\"thinking\",\"thinking\":\"\"}}}}\n\ndata: {\"type\":\"content-delta\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"thinking\":\"hm\"}}}}\n\n",
            "data: {\"type\":\"content-start\",\"index\":1,\"delta\":{\"message\":{\"content\":{\"type\":\"text\",\"text\":\"\"}}}}\n\ndata: {\"type\":\"content-delta\",\"index\":1,\"delta\":{\"message\":{\"content\":{\"text\":\"Hel\"}}}}\r\n\r\n",
            "data: {\"type\":\"content-delta\",\"index\":1,\"delta\":{\"message\":{\"content\":{\"text\":\"lo\"}}}}\n\n",
            "data: {\"type\":\"message-end\",\"delta\":{\"finish_reason\":\"COMPLETE\",\"usage\":{\"tokens\":{\"input_tokens\":10,\"output_tokens\":4}}}}\n\n",
        ]);
        assert!(
            matches!(&events[0], AssistantMessageEvent::Start { model } if model == "command-a-03-2025")
        );
        assert!(
            matches!(&events[1], AssistantMessageEvent::ThinkingDelta { delta } if delta == "hm")
        );
        match events.last().unwrap() {
            AssistantMessageEvent::Done {
                content,
                stop_reason,
                usage,
            } => {
                assert_eq!(*stop_reason, StopReason::Stop);
                assert_eq!((usage.input, usage.output, usage.total), (10, 4, 14));
                assert_eq!(
                    content,
                    &vec![Content::thinking("hm", None), Content::text("Hello")]
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn tool_calls_assemble_and_map_to_tool_use() {
        let events = run(&[
            "data: {\"type\":\"tool-call-start\",\"index\":0,\"delta\":{\"message\":{\"tool_calls\":{\"id\":\"t1\",\"type\":\"function\",\"function\":{\"name\":\"read\",\"arguments\":\"\"}}}}}\n\n",
            "data: {\"type\":\"tool-call-delta\",\"index\":0,\"delta\":{\"message\":{\"tool_calls\":{\"function\":{\"arguments\":\"{\\\"path\\\":\"}}}}}\n\n",
            "data: {\"type\":\"tool-call-delta\",\"index\":0,\"delta\":{\"message\":{\"tool_calls\":{\"function\":{\"arguments\":\"\\\"a\\\"}\"}}}}}\n\n",
            "data: {\"type\":\"message-end\",\"delta\":{\"finish_reason\":\"TOOL_CALL\",\"usage\":{\"billed_units\":{\"input_tokens\":1,\"output_tokens\":2}}}}\n\n",
        ]);
        match events.last().unwrap() {
            AssistantMessageEvent::Done {
                content,
                stop_reason,
                usage,
            } => {
                assert_eq!(*stop_reason, StopReason::ToolUse);
                assert_eq!(usage.output, 2, "billed_units is the fallback");
                assert_eq!(
                    content,
                    &vec![Content::ToolCall(ToolCall {
                        id: "t1".into(),
                        name: "read".into(),
                        arguments: json!({"path": "a"}),
                    })]
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn error_finish_reasons_emit_an_error_event_before_done() {
        let events =
            run(&["data: {\"type\":\"message-end\",\"delta\":{\"finish_reason\":\"ERROR\"}}\n\n"]);
        let kinds: Vec<_> = events
            .iter()
            .map(|event| match event {
                AssistantMessageEvent::Start { .. } => "start",
                AssistantMessageEvent::Error { .. } => "error",
                AssistantMessageEvent::Done { .. } => "done",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["start", "error", "done"]);
    }

    #[test]
    fn eof_without_message_end_still_completes() {
        let events = run(&[
            "data: {\"type\":\"content-delta\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"text\":\"hi\"}}}}\n\n",
        ]);
        assert!(matches!(
            events.last().unwrap(),
            AssistantMessageEvent::Done {
                stop_reason: StopReason::Stop,
                ..
            }
        ));
    }
}
