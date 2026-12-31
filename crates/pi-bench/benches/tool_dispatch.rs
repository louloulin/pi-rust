//! Tool-batch dispatch cost in `pi-agent-core`.
//!
//! `execute_tool_calls` (`agent_loop.rs`) prepares every call in a batch,
//! decides sequential vs parallel from `ToolExecutor::execution_mode`, and
//! joins the results back in source order. That scheduling path — not the
//! tool's own work — is what the parity report's "tool dispatch" line covers,
//! so the fixture tools return immediately and the benchmark measures the
//! loop's own overhead per batch size.
//!
//! Two batches are measured: a 1-call batch (the common single-tool turn) and
//! an 8-call batch (a fan-out turn), both through the real `AgentLoop::run`.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::stream;
use pi_agent_core::tools::ToolExecutor;
use pi_agent_core::{Agent, AgentError, AgentOptions};
use pi_ai::stream::{AssistantMessageEventStream, StreamFn};
use pi_ai::types::SimpleStreamOptions;
use pi_ai::StreamError;
use pi_protocol::{
    Api, AssistantMessage, AssistantMessageEvent, Content, Context as AgentContext, Message, Model,
    ProviderId, Role, StopReason, TextContent, ToolCall, ToolDefinition, ToolExecutionMode,
    ToolResult, Usage,
};
use tokio_util::sync::CancellationToken;

use criterion::{criterion_group, criterion_main, Criterion, Throughput};

const BATCH: usize = 8;

fn faux_model() -> Model {
    Model {
        provider: ProviderId::new("faux"),
        id: "faux-model".into(),
        api: Api::Faux,
        label: None,
        context_window: 1024,
        max_output_tokens: 256,
    }
}

fn text_message(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![Content::Text(TextContent { text: text.into() })],
        model: None,
    }
}

fn tool_call_message(calls: usize) -> AssistantMessage {
    AssistantMessage {
        model: "faux-model".into(),
        content: (0..calls)
            .map(|index| {
                Content::ToolCall(ToolCall {
                    id: format!("call-{index}"),
                    name: "noop".into(),
                    arguments: serde_json::json!({}),
                })
            })
            .collect(),
        stop_reason: StopReason::ToolUse,
        usage: Usage::default(),
        error_message: None,
    }
}

fn text_reply(text: &str) -> AssistantMessage {
    AssistantMessage {
        model: "faux-model".into(),
        content: vec![Content::text(text)],
        stop_reason: StopReason::Stop,
        usage: Usage::default(),
        error_message: None,
    }
}

/// A scripted stream that answers the tool batch once, then ends the turn.
struct ScriptedStream {
    responses: Mutex<Vec<AssistantMessage>>,
}

#[async_trait]
impl StreamFn for ScriptedStream {
    async fn stream_simple(
        &self,
        _model: &Model,
        _ctx: &AgentContext,
        _options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let mut responses = self.responses.lock().expect("scripted responses");
        let message = responses
            .pop()
            .ok_or_else(|| StreamError::Malformed("scripted stream exhausted".into()))?;
        let events = vec![
            Ok(AssistantMessageEvent::Start {
                model: message.model.clone(),
            }),
            Ok(AssistantMessageEvent::Done {
                content: message.content,
                stop_reason: message.stop_reason,
                usage: message.usage,
            }),
        ];
        Ok(Box::pin(stream::iter(events)))
    }
}

/// A tool that returns immediately; the measured cost is the loop's dispatch,
/// not the tool body.
struct NoopExecutor;

#[async_trait]
impl ToolExecutor for NoopExecutor {
    fn definitions(&self) -> Vec<ToolDefinition> {
        vec![ToolDefinition {
            name: "noop".into(),
            label: "noop".into(),
            description: "immediate tool".into(),
            parameters: serde_json::json!({"type": "object"}),
            metadata: None,
        }]
    }

    fn execution_mode(&self, _tool_name: &str) -> ToolExecutionMode {
        ToolExecutionMode::Parallel
    }

    async fn execute(
        &self,
        call: &ToolCall,
        _signal: CancellationToken,
    ) -> Result<ToolResult, AgentError> {
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            content: Box::new(Content::text("ok")),
            is_error: false,
            details: None,
            added_tool_names: None,
            images: Vec::new(),
        })
    }
}

/// Run one batch of `calls` no-op tool calls through the real agent loop.
fn run_batch(calls: usize) -> usize {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    runtime.block_on(async move {
        let stream = Arc::new(ScriptedStream {
            // `pop` is LIFO, so push the closing reply first.
            responses: Mutex::new(vec![text_reply("done"), tool_call_message(calls)]),
        });
        let mut agent = Agent::new(
            AgentOptions::new(faux_model(), stream, "you are pi")
                .with_tool_executor(Arc::new(NoopExecutor)),
        );
        agent
            .loop_mut()
            .run(vec![text_message("go")], |_| {})
            .await
            .expect("loop runs");
        calls
    })
}

fn bench_tool_dispatch(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("pi-agent-core/tools");
    group.throughput(Throughput::Elements(1));
    group.bench_function("dispatch_1_call", |bencher| {
        bencher.iter(|| run_batch(1));
    });
    group.throughput(Throughput::Elements(BATCH as u64));
    group.bench_function("dispatch_8_calls", |bencher| {
        bencher.iter(|| run_batch(BATCH));
    });
    group.finish();
}

criterion_group!(benches, bench_tool_dispatch);
criterion_main!(benches);
