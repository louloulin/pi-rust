//! `PiAiModels` over a scripted stream function: what the adapter keeps of thinking blocks, tool calls, timing, and
//! multi-block tool results.

use std::sync::Arc;

use async_trait::async_trait;
use futures::stream;
use parking_lot::Mutex;
use pi_ai::{AssistantMessageEventStream, SimpleStreamOptions, StreamError, StreamFn};
use pi_durable::harness::models::to_protocol_context;
use pi_durable::harness::{HarnessModels, PiAiModels, StreamOptions};
use pi_protocol::{
    Api, AssistantMessageEvent, Content, Context, Model, ProviderId, StopReason, Usage,
};
use serde_json::{json, Value};

struct Scripted {
    events: Vec<AssistantMessageEvent>,
    seen: Mutex<Vec<Context>>,
}

#[async_trait]
impl StreamFn for Scripted {
    async fn stream_simple(
        &self,
        _model: &Model,
        ctx: &Context,
        _options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        self.seen.lock().push(ctx.clone());
        let events: Vec<Result<AssistantMessageEvent, StreamError>> =
            self.events.clone().into_iter().map(Ok).collect();
        Ok(Box::pin(stream::iter(events)))
    }
}

fn adapter(
    events: Vec<AssistantMessageEvent>,
) -> (PiAiModels, Arc<Scripted>, pi_durable::harness::ModelInfo) {
    let mut catalog = pi_ai::Models::new();
    catalog.set_provider(
        ProviderId::new("p"),
        vec![Model {
            provider: ProviderId::new("p"),
            id: "m".into(),
            api: Api::OpenAiChatCompletions,
            label: None,
            context_window: 1000,
            max_output_tokens: 100,
        }],
    );
    let scripted = Arc::new(Scripted {
        events,
        seen: Mutex::new(Vec::new()),
    });
    let models = PiAiModels::new(catalog, scripted.clone());
    let info = models.get_model("p", "m").unwrap();
    (models, scripted, info)
}

#[tokio::test]
async fn partials_and_final_keep_thinking_and_tool_calls_and_set_duration() {
    let (models, _, info) = adapter(vec![
        AssistantMessageEvent::ThinkingDelta { delta: "hm".into() },
        AssistantMessageEvent::ThinkingDelta { delta: "m".into() },
        AssistantMessageEvent::TextDelta { delta: "hi".into() },
        AssistantMessageEvent::ToolCallDelta {
            index: 0,
            id: Some("c1".into()),
            name: Some("echo".into()),
            arguments_delta: Some("{\"a\":".into()),
        },
        AssistantMessageEvent::ToolCallDelta {
            index: 0,
            id: None,
            name: None,
            arguments_delta: Some("1}".into()),
        },
        AssistantMessageEvent::Aborted,
    ]);
    let partials: Mutex<Vec<Value>> = Mutex::new(Vec::new());
    let message = models
        .stream(
            &info,
            &[json!({"role": "user", "content": "x", "timestamp": 1})],
            &StreamOptions::default(),
            &|partial| partials.lock().push(partial.clone()),
        )
        .await
        .unwrap();
    let last = partials.lock().last().unwrap().clone();
    let expected = json!([
        {"type": "thinking", "thinking": "hmm"},
        {"type": "text", "text": "hi"},
        {"type": "toolCall", "id": "c1", "name": "echo", "arguments": {"a": 1}},
    ]);
    assert_eq!(last["content"], expected);
    assert!(last.get("durationMs").is_none());
    // The aborted message keeps every block, not just the text, and carries the elapsed time.
    assert_eq!(message["stopReason"], "aborted");
    assert_eq!(message["content"], expected);
    assert!(message["durationMs"].is_u64(), "{message}");
}

#[tokio::test]
async fn done_message_has_duration_and_redacted_thinking_round_trips() {
    let thinking = Content::Thinking(pi_protocol::ThinkingContent {
        thinking: String::new(),
        signature: Some("sig".into()),
        redacted: true,
    });
    let (models, scripted, info) = adapter(vec![AssistantMessageEvent::Done {
        content: vec![thinking, Content::text("ok")],
        stop_reason: StopReason::Stop,
        usage: Usage::default(),
    }]);
    let message = models
        .stream(
            &info,
            &[json!({"role": "user", "content": "x", "timestamp": 1})],
            &StreamOptions::default(),
            &|_| {},
        )
        .await
        .unwrap();
    assert!(message["durationMs"].is_u64());
    assert_eq!(
        message["content"][0],
        json!({"type": "thinking", "thinking": "", "thinkingSignature": "sig", "redacted": true})
    );
    // Replaying the message sends the redacted flag back.
    let context = to_protocol_context(&[
        json!({"role": "user", "content": "x", "timestamp": 1}),
        message,
    ]);
    assert!(matches!(&context.messages[1].content[0], Content::Thinking(t) if t.redacted));
    assert_eq!(scripted.seen.lock().len(), 1);
}

#[test]
fn multi_block_tool_results_keep_every_text_and_image() {
    let result = |content: Value| {
        let context = to_protocol_context(&[json!({
            "role": "toolResult", "toolCallId": "c", "toolName": "t", "content": content, "isError": false,
            "addedToolNames": ["x"], "timestamp": 1
        })]);
        match &context.messages[0].content[0] {
            Content::ToolResult(result) => result.clone(),
            other => panic!("{other:?}"),
        }
    };
    let mixed = result(json!([
        {"type": "text", "text": "one"},
        {"type": "image", "mimeType": "image/png", "data": "AAA"},
        {"type": "text", "text": "two"},
        {"type": "image", "mimeType": "image/png", "data": "BBB"},
    ]));
    assert_eq!(*mixed.content, Content::text("one\ntwo"));
    assert_eq!(mixed.images.len(), 2);
    assert_eq!(mixed.added_tool_names, Some(vec!["x".to_owned()]));
    let images_only = result(json!([
        {"type": "image", "mimeType": "image/png", "data": "AAA"},
        {"type": "image", "mimeType": "image/png", "data": "BBB"},
    ]));
    assert!(matches!(&*images_only.content, Content::Image(image) if image.data == "AAA"));
    assert_eq!(images_only.images.len(), 1);
    assert_eq!(*result(json!([])).content, Content::text(""));
}
