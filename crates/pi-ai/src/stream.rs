//! Streaming API surface.
//!
//! Stage 0 only declares the trait and the event-stream wrapper. Stage 1
//! fills in the OpenAI / Anthropic adapters and the faux provider used by
//! `pi-agent-core` tests.

use std::sync::Arc;

use async_trait::async_trait;
use futures::Stream;
use pi_protocol::{AssistantMessage, AssistantMessageEvent, Content, Context, Model, StopReason};
use std::pin::Pin;

use crate::types::{SimpleStreamOptions, StreamError};

/// Boxed async stream of assistant message events.
pub type AssistantMessageEventStream =
    Pin<Box<dyn Stream<Item = Result<AssistantMessageEvent, StreamError>> + Send>>;

/// Streaming trait used by `pi-agent-core`.
///
/// Mirrors `StreamFn` in `packages/agent/src/types.ts`. Implementors must:
///
/// * Never panic for request/model/runtime failures — encode them in the
///   returned stream as `AssistantMessageEvent::Error` followed by
///   `AssistantMessageEvent::Done { stop_reason: Error, .. }`.
/// * Honour `SimpleStreamOptions::signal` and emit `Done { stop_reason:
///   Aborted, .. }` promptly after cancellation.
#[async_trait]
pub trait StreamFn: Send + Sync {
    /// Stream a single assistant turn.
    async fn stream_simple(
        &self,
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError>;
}

/// Convenience alias for an `Arc<dyn StreamFn>`.
pub type SharedStreamFn = Arc<dyn StreamFn>;

/// `Arc<T>` is itself a [`StreamFn`], so decorators such as
/// [`crate::retry::RetryStreamFn`] can wrap a [`SharedStreamFn`] the same way
/// they wrap a concrete adapter.
#[async_trait]
impl<T: StreamFn + ?Sized> StreamFn for Arc<T> {
    async fn stream_simple(
        &self,
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        (**self).stream_simple(model, ctx, options).await
    }
}

/// The live "response so far" built from native events — upstream's shared
/// `partial` message.
///
/// [`PartialAssistant::process`] folds one native event into the message and
/// returns the block boundary events (`*_start`, and `*_end` for the block a
/// new one replaces) that must be emitted *before* that event, each carrying a
/// snapshot of the message at that moment. A provider that emits block events
/// itself is followed, not duplicated: its `*_start` opens the block, so no
/// second one is synthesized.
#[derive(Debug, Clone)]
pub struct PartialAssistant {
    message: AssistantMessage,
    open: Option<OpenBlock>,
    /// Native tool-call `index` to content index.
    tool_blocks: std::collections::HashMap<u32, usize>,
    /// Raw argument fragments per tool-call content index.
    tool_arguments: std::collections::HashMap<usize, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenBlock {
    Text(usize),
    Thinking(usize),
    ToolCall(usize),
}

impl Default for PartialAssistant {
    fn default() -> Self {
        Self::new()
    }
}

impl PartialAssistant {
    /// An empty response.
    pub fn new() -> Self {
        Self {
            message: AssistantMessage {
                model: String::new(),
                content: Vec::new(),
                stop_reason: StopReason::Stop,
                usage: pi_protocol::Usage::default(),
                error_message: None,
            },
            open: None,
            tool_blocks: Default::default(),
            tool_arguments: Default::default(),
        }
    }

    /// The response so far.
    pub fn message(&self) -> &AssistantMessage {
        &self.message
    }

    fn snapshot(&self) -> Option<Box<AssistantMessage>> {
        Some(Box::new(self.message.clone()))
    }

    fn push_block(&mut self, block: Content) -> usize {
        self.message.content.push(block);
        self.message.content.len() - 1
    }

    /// The `*_end` event for the open block, closing it.
    fn close(&mut self) -> Option<AssistantMessageEvent> {
        let open = self.open.take()?;
        Some(match open {
            OpenBlock::Text(index) => {
                let content = match self.message.content.get(index) {
                    Some(Content::Text(text)) => text.text.clone(),
                    _ => String::new(),
                };
                AssistantMessageEvent::TextEnd {
                    content_index: index as u32,
                    content,
                    partial: self.snapshot(),
                }
            }
            OpenBlock::Thinking(index) => {
                let content = match self.message.content.get(index) {
                    Some(Content::Thinking(thinking)) => thinking.thinking.clone(),
                    _ => String::new(),
                };
                AssistantMessageEvent::ThinkingEnd {
                    content_index: index as u32,
                    content,
                    partial: self.snapshot(),
                }
            }
            OpenBlock::ToolCall(index) => {
                if let (Some(raw), Some(Content::ToolCall(call))) = (
                    self.tool_arguments.get(&index),
                    self.message.content.get_mut(index),
                ) {
                    if let Ok(parsed) = crate::json_parse::parse_value_with_repair(raw) {
                        call.arguments = parsed;
                    }
                }
                let tool_call = match self.message.content.get(index) {
                    Some(Content::ToolCall(call)) => call.clone(),
                    _ => pi_protocol::ToolCall {
                        id: String::new(),
                        name: String::new(),
                        arguments: serde_json::json!({}),
                    },
                };
                AssistantMessageEvent::ToolCallEnd {
                    content_index: index as u32,
                    tool_call,
                    partial: self.snapshot(),
                }
            }
        })
    }

    /// Fold `event` into the message; the returned events go out before it.
    pub fn process(&mut self, event: &AssistantMessageEvent) -> Vec<AssistantMessageEvent> {
        let mut before = Vec::new();
        match event {
            AssistantMessageEvent::Start { model } => {
                if !model.is_empty() {
                    self.message.model = model.clone();
                }
            }
            AssistantMessageEvent::TextDelta { delta } => {
                let index = match self.open {
                    Some(OpenBlock::Text(index)) => index,
                    _ => {
                        before.extend(self.close());
                        let index = self.push_block(Content::text(""));
                        self.open = Some(OpenBlock::Text(index));
                        before.push(AssistantMessageEvent::TextStart {
                            content_index: index as u32,
                            partial: self.snapshot(),
                        });
                        index
                    }
                };
                if let Some(Content::Text(text)) = self.message.content.get_mut(index) {
                    text.text.push_str(delta);
                }
            }
            AssistantMessageEvent::ThinkingDelta { delta } => {
                let index = match self.open {
                    Some(OpenBlock::Thinking(index)) => index,
                    _ => {
                        before.extend(self.close());
                        let index = self.push_block(Content::thinking("", None));
                        self.open = Some(OpenBlock::Thinking(index));
                        before.push(AssistantMessageEvent::ThinkingStart {
                            content_index: index as u32,
                            partial: self.snapshot(),
                        });
                        index
                    }
                };
                if let Some(Content::Thinking(thinking)) = self.message.content.get_mut(index) {
                    thinking.thinking.push_str(delta);
                }
            }
            AssistantMessageEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments_delta,
            } => {
                let known = self.tool_blocks.get(index).copied();
                let content_index = match known {
                    Some(content_index)
                        if self.open == Some(OpenBlock::ToolCall(content_index)) =>
                    {
                        content_index
                    }
                    Some(content_index) => {
                        // Deltas for an earlier call resume it without a
                        // second `start`.
                        before.extend(self.close());
                        self.open = Some(OpenBlock::ToolCall(content_index));
                        content_index
                    }
                    None => {
                        before.extend(self.close());
                        let content_index =
                            self.push_block(Content::ToolCall(pi_protocol::ToolCall {
                                id: String::new(),
                                name: String::new(),
                                arguments: serde_json::json!({}),
                            }));
                        self.tool_blocks.insert(*index, content_index);
                        self.open = Some(OpenBlock::ToolCall(content_index));
                        before.push(AssistantMessageEvent::ToolCallStart {
                            content_index: content_index as u32,
                            partial: self.snapshot(),
                        });
                        content_index
                    }
                };
                if let Some(Content::ToolCall(call)) = self.message.content.get_mut(content_index) {
                    if let Some(id) = id.as_deref().filter(|id| !id.is_empty()) {
                        call.id = id.to_string();
                    }
                    if let Some(name) = name.as_deref().filter(|name| !name.is_empty()) {
                        call.name = name.to_string();
                    }
                    if let Some(delta) = arguments_delta.as_deref() {
                        let buffer = self.tool_arguments.entry(content_index).or_default();
                        buffer.push_str(delta);
                        call.arguments = crate::json_parse::parse_streaming_json(Some(buffer));
                    }
                }
            }
            // A provider's own block events: follow them.
            AssistantMessageEvent::TextStart { .. } => {
                before.extend(self.close());
                let index = self.push_block(Content::text(""));
                self.open = Some(OpenBlock::Text(index));
            }
            AssistantMessageEvent::ThinkingStart { .. } => {
                before.extend(self.close());
                let index = self.push_block(Content::thinking("", None));
                self.open = Some(OpenBlock::Thinking(index));
            }
            AssistantMessageEvent::ToolCallStart { .. } => {
                before.extend(self.close());
                // The native tool index is unknown here; deltas that follow
                // carry it and find no block, which is acceptable for the
                // rare provider that emits its own events.
                let index = self.push_block(Content::ToolCall(pi_protocol::ToolCall {
                    id: String::new(),
                    name: String::new(),
                    arguments: serde_json::json!({}),
                }));
                self.open = Some(OpenBlock::ToolCall(index));
            }
            AssistantMessageEvent::TextEnd { .. }
            | AssistantMessageEvent::ThinkingEnd { .. }
            | AssistantMessageEvent::ToolCallEnd { .. } => {
                self.open = None;
            }
            AssistantMessageEvent::Done {
                content,
                stop_reason,
                usage,
            } => {
                before.extend(self.close());
                self.message.content = content.clone();
                self.message.stop_reason = *stop_reason;
                self.message.usage = *usage;
            }
            AssistantMessageEvent::Aborted => {
                before.extend(self.close());
                self.message.stop_reason = StopReason::Aborted;
            }
            AssistantMessageEvent::Error { message } => {
                before.extend(self.close());
                self.message.stop_reason = StopReason::Error;
                self.message.error_message = Some(message.clone());
            }
        }
        before
    }
}

/// Wrap `inner` so it also carries upstream's block events: a `*_start` when
/// a text, thinking or tool-call block opens and a `*_end` when it closes,
/// each with a `partial` snapshot of the response so far. Every event of
/// `inner` is forwarded unchanged and in order, after the boundary events it
/// triggers.
pub fn with_block_events(inner: AssistantMessageEventStream) -> AssistantMessageEventStream {
    use futures::StreamExt;

    let mut partial = PartialAssistant::new();
    Box::pin(inner.flat_map(move |item| {
        let items: Vec<Result<AssistantMessageEvent, StreamError>> = match item {
            Ok(event) => {
                let mut items: Vec<_> = partial.process(&event).into_iter().map(Ok).collect();
                items.push(Ok(event));
                items
            }
            Err(error) => vec![Err(error)],
        };
        futures::stream::iter(items)
    }))
}

#[cfg(test)]
mod block_event_tests {
    use super::*;
    use futures::StreamExt;

    fn run(events: Vec<AssistantMessageEvent>) -> Vec<AssistantMessageEvent> {
        let source: AssistantMessageEventStream =
            Box::pin(futures::stream::iter(events.into_iter().map(Ok)));
        futures::executor::block_on(
            with_block_events(source)
                .map(|event| event.unwrap())
                .collect(),
        )
    }

    fn done(content: Vec<Content>) -> AssistantMessageEvent {
        AssistantMessageEvent::Done {
            content,
            stop_reason: StopReason::Stop,
            usage: pi_protocol::Usage::default(),
        }
    }

    fn tool_delta(
        index: u32,
        id: Option<&str>,
        name: Option<&str>,
        args: &str,
    ) -> AssistantMessageEvent {
        AssistantMessageEvent::ToolCallDelta {
            index,
            id: id.map(str::to_string),
            name: name.map(str::to_string),
            arguments_delta: Some(args.to_string()),
        }
    }

    fn kinds(events: &[AssistantMessageEvent]) -> Vec<&'static str> {
        events
            .iter()
            .map(|event| match event {
                AssistantMessageEvent::Start { .. } => "start",
                AssistantMessageEvent::TextStart { .. } => "text_start",
                AssistantMessageEvent::TextDelta { .. } => "text_delta",
                AssistantMessageEvent::TextEnd { .. } => "text_end",
                AssistantMessageEvent::ThinkingStart { .. } => "thinking_start",
                AssistantMessageEvent::ThinkingDelta { .. } => "thinking_delta",
                AssistantMessageEvent::ThinkingEnd { .. } => "thinking_end",
                AssistantMessageEvent::ToolCallStart { .. } => "toolcall_start",
                AssistantMessageEvent::ToolCallDelta { .. } => "toolcall_delta",
                AssistantMessageEvent::ToolCallEnd { .. } => "toolcall_end",
                AssistantMessageEvent::Done { .. } => "done",
                AssistantMessageEvent::Aborted => "aborted",
                AssistantMessageEvent::Error { .. } => "error",
            })
            .collect()
    }

    #[test]
    fn blocks_are_bracketed_in_order_with_partials() {
        let out = run(vec![
            AssistantMessageEvent::Start { model: "m".into() },
            AssistantMessageEvent::ThinkingDelta { delta: "hm".into() },
            AssistantMessageEvent::TextDelta { delta: "he".into() },
            AssistantMessageEvent::TextDelta {
                delta: "llo".into(),
            },
            tool_delta(0, Some("c1"), Some("read"), "{\"path\":"),
            tool_delta(0, None, None, "\"a\"}"),
            done(vec![Content::text("hello")]),
        ]);
        assert_eq!(
            kinds(&out),
            [
                "start",
                "thinking_start",
                "thinking_delta",
                "thinking_end",
                "text_start",
                "text_delta",
                "text_delta",
                "text_end",
                "toolcall_start",
                "toolcall_delta",
                "toolcall_delta",
                "toolcall_end",
                "done",
            ]
        );
        // `*_start` blocks are empty; `*_end` carries the finished block and
        // a partial that already contains it.
        match &out[1] {
            AssistantMessageEvent::ThinkingStart {
                content_index: 0,
                partial,
            } => {
                let partial = partial.as_ref().expect("partial");
                assert_eq!(partial.model, "m");
                assert_eq!(partial.content, vec![Content::thinking("", None)]);
            }
            other => panic!("{other:?}"),
        }
        match &out[7] {
            AssistantMessageEvent::TextEnd {
                content_index: 1,
                content,
                partial,
            } => {
                assert_eq!(content, "hello");
                assert_eq!(partial.as_ref().unwrap().content.len(), 2);
            }
            other => panic!("{other:?}"),
        }
        match &out[11] {
            AssistantMessageEvent::ToolCallEnd {
                content_index: 2,
                tool_call,
                ..
            } => {
                assert_eq!(tool_call.id, "c1");
                assert_eq!(tool_call.name, "read");
                assert_eq!(tool_call.arguments, serde_json::json!({"path": "a"}));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn native_block_events_are_followed_not_duplicated() {
        let out = run(vec![
            AssistantMessageEvent::Start { model: "m".into() },
            AssistantMessageEvent::TextStart {
                content_index: 0,
                partial: None,
            },
            AssistantMessageEvent::TextDelta { delta: "a".into() },
            AssistantMessageEvent::TextEnd {
                content_index: 0,
                content: "a".into(),
                partial: None,
            },
            AssistantMessageEvent::TextStart {
                content_index: 1,
                partial: None,
            },
            AssistantMessageEvent::TextDelta { delta: "b".into() },
            done(vec![Content::text("a"), Content::text("b")]),
        ]);
        // Two native blocks, one synthesized `text_end` for the unclosed
        // second block; no extra starts.
        assert_eq!(
            kinds(&out),
            [
                "start",
                "text_start",
                "text_delta",
                "text_end",
                "text_start",
                "text_delta",
                "text_end",
                "done"
            ]
        );
    }

    #[test]
    fn terminal_events_close_the_open_block() {
        let out = run(vec![
            AssistantMessageEvent::TextDelta { delta: "x".into() },
            AssistantMessageEvent::Error {
                message: "boom".into(),
            },
        ]);
        assert_eq!(
            kinds(&out),
            ["text_start", "text_delta", "text_end", "error"]
        );
    }
}
