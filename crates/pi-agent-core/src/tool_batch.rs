//! Tool batch execution — the Rust port of `executeToolCalls`,
//! `executeToolCallsSequential`, `executeToolCallsParallel` and
//! `failToolCallsFromTruncatedMessage` in `packages/agent/src/agent-loop.ts`.
//!
//! A batch is serialized when the loop is configured
//! [`ToolExecutionMode::Sequential`] — or when any call in it belongs to a
//! tool whose [`execution_mode`](ToolExecutor::execution_mode) is
//! `Sequential` — and otherwise prepared in source order and executed
//! concurrently. Results are always returned in source order.
//!
//! Every call is prepared by [`prepare_tool_call`] (lookup, argument
//! preparation, validation, `before_tool_call`, abort checks), executed
//! through [`ToolExecutor::execute_with_outcome`] and finalized by the
//! `after_tool_call` hook. Tool failures never abort the turn: they surface
//! as `is_error: true` results so the model can react to them.
//!
//! # Cancellation
//!
//! The sequential path stops after the call that observes the abort; the
//! parallel path stops preparing once aborted and finalizes a
//! queued-but-not-yet-started call as an `Operation aborted` error result.
//! Preparation itself re-checks the signal, so a call prepared after the
//! abort fired never reaches the executor.

use std::sync::Arc;

use pi_protocol::{
    AssistantMessage, Content, Message, Role, ToolCall, ToolDefinition, ToolExecutionMode,
    ToolResult,
};
use pi_telemetry::{SpanOptions, SpanRef, SpanStatus, TelemetryContextExt};
use tokio_util::sync::CancellationToken;

use crate::agent_loop::{AgentError, EventObserver};
use crate::events::AgentEvent;
use crate::hooks::AgentHookAdapter;
use crate::telemetry::{attribute_name, span_name, tool_attributes};
use crate::tool_call::{
    aborted_tool_result, error_tool_result, prepare_tool_call, CallPreparation,
};
use crate::tools::{ToolExecutor, ToolOutcome};

/// Everything a batch needs besides the calls themselves.
#[derive(Clone, Copy)]
pub(crate) struct ToolBatchContext<'a> {
    /// Executor the calls dispatch to. `None` fails every call as unknown.
    pub executor: Option<&'a Arc<dyn ToolExecutor>>,
    /// Tool definitions advertised to the model this turn — the lookup table
    /// for "Tool X not found".
    pub tools: &'a [ToolDefinition],
    /// Hooks consulted around each call.
    pub hooks: &'a AgentHookAdapter,
    /// The run's abort signal.
    pub signal: &'a CancellationToken,
    /// Live event sink.
    pub observer: Option<&'a EventObserver>,
    /// Telemetry parent for per-call spans.
    pub telemetry: Option<&'a SpanRef>,
}

/// The finalized results of one batch.
pub(crate) struct ExecutedToolBatch {
    /// One result per finalized call, in source order.
    pub results: Vec<ToolResult>,
    /// Upstream `shouldTerminateToolBatch`: every finalized call requested
    /// termination (and there was at least one).
    pub terminate: bool,
}

impl ExecutedToolBatch {
    fn from_outcomes(outcomes: Vec<ToolOutcome>) -> Self {
        let terminate = !outcomes.is_empty() && outcomes.iter().all(|outcome| outcome.terminate);
        Self {
            results: outcomes.into_iter().map(|outcome| outcome.result).collect(),
            terminate,
        }
    }
}

/// The tool calls an assistant message carries, in source order.
pub(crate) fn tool_calls(message: &AssistantMessage) -> Vec<&ToolCall> {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            Content::ToolCall(call) => Some(call),
            _ => None,
        })
        .collect()
}

/// Execute the tool calls of `assistant_message`.
pub(crate) async fn execute_tool_calls(
    ctx: ToolBatchContext<'_>,
    assistant_message: &AssistantMessage,
    mode: ToolExecutionMode,
) -> ExecutedToolBatch {
    let calls = tool_calls(assistant_message);
    if calls.is_empty() {
        return ExecutedToolBatch {
            results: Vec::new(),
            terminate: false,
        };
    }
    // Without an executor every call fails as unknown, so there is nothing
    // to run concurrently.
    let sequential = match ctx.executor {
        None => true,
        Some(executor) => {
            mode == ToolExecutionMode::Sequential
                || calls.iter().any(|call| {
                    executor.execution_mode(&call.name) == ToolExecutionMode::Sequential
                })
        }
    };
    if sequential {
        execute_batch_sequential(ctx, &calls).await
    } else {
        execute_batch_parallel(ctx, &calls).await
    }
}

/// Fail every tool call of a message the provider cut off at the output
/// token limit (upstream `failToolCallsFromTruncatedMessage`).
///
/// Streamed arguments of a truncated message may parse and validate while
/// being silently incomplete, so none of the calls is safe to run. Each gets
/// a start / end pair and an error result telling the model to re-issue it.
pub(crate) fn fail_truncated_tool_calls(
    observer: Option<&EventObserver>,
    assistant_message: &AssistantMessage,
) -> ExecutedToolBatch {
    let outcomes = tool_calls(assistant_message)
        .into_iter()
        .map(|call| {
            emit_tool_start(observer, call);
            let result = error_tool_result(
                call,
                format!(
                    "Tool call \"{}\" was not executed: the response hit the output token \
                     limit, so its arguments may be truncated. Re-issue the tool call with \
                     complete arguments.",
                    call.name
                ),
            );
            // Not executed, so no duration (upstream omits `durationMs`).
            emit_tool_end(observer, call, &result, None);
            emit_tool_result_message(observer, &result);
            ToolOutcome::from(result)
        })
        .collect();
    ExecutedToolBatch::from_outcomes(outcomes)
}

/// Serialized dispatch — each call is prepared, executed and finalized
/// before the next one starts.
///
/// `ToolExecutionStart` is emitted **before** the call is prepared and
/// `ToolExecutionEnd` once the result is finalized, so a consumer can render
/// the call as running for its whole real lifetime. `duration_ms` measures
/// only the `execute()` of this one call (upstream `durationMs`; hooks and
/// validation are not counted, and a call that never reached the executor has
/// none). Each tool-result message is emitted as soon as its call finishes
/// (upstream order), not after the whole batch.
async fn execute_batch_sequential(
    ctx: ToolBatchContext<'_>,
    calls: &[&ToolCall],
) -> ExecutedToolBatch {
    let mut outcomes = Vec::with_capacity(calls.len());
    for call in calls {
        emit_tool_start(ctx.observer, call);
        let (outcome, duration_ms) = match prepare_call(ctx, call).await {
            CallPreparation::Immediate { result, terminate } => {
                (ToolOutcome { result, terminate }, None)
            }
            CallPreparation::Execute(prepared) => run_call(ctx, &prepared).await,
        };
        emit_tool_end(ctx.observer, call, &outcome.result, duration_ms);
        emit_tool_result_message(ctx.observer, &outcome.result);
        outcomes.push(outcome);
        if ctx.signal.is_cancelled() {
            break;
        }
    }
    ExecutedToolBatch::from_outcomes(outcomes)
}

/// Concurrent dispatch — every call is prepared in source order (so the
/// `before_tool_call` hook still observes the batch in model order), the
/// allowed calls run concurrently, and their results are folded back into
/// source order.
///
/// Every `ToolExecutionStart` is emitted during the preparation pass, i.e.
/// **before any of the batch's calls is awaited for execution**, and each
/// `ToolExecutionEnd` is emitted by the future that ran that call.
async fn execute_batch_parallel(
    ctx: ToolBatchContext<'_>,
    calls: &[&ToolCall],
) -> ExecutedToolBatch {
    let mut slots: Vec<Option<ToolOutcome>> = Vec::with_capacity(calls.len());
    let mut prepared: Vec<(usize, &ToolCall, ToolCall)> = Vec::with_capacity(calls.len());

    for call in calls {
        emit_tool_start(ctx.observer, call);
        match prepare_call(ctx, call).await {
            CallPreparation::Immediate { result, terminate } => {
                emit_tool_end(ctx.observer, call, &result, None);
                slots.push(Some(ToolOutcome { result, terminate }));
            }
            CallPreparation::Execute(patched) => {
                prepared.push((slots.len(), call, patched));
                slots.push(None);
            }
        }
        if ctx.signal.is_cancelled() {
            break;
        }
    }

    // Each queued call checks the signal once more right before it starts,
    // so an abort that lands between the preparation loop and the join still
    // short-circuits execution — and still emits a matching
    // `ToolExecutionEnd`, because its start was already emitted.
    let futures = prepared.iter().map(|(slot, original, call)| async move {
        let (outcome, duration_ms) = if ctx.signal.is_cancelled() {
            (ToolOutcome::from(aborted_tool_result(call)), None)
        } else {
            run_call(ctx, call).await
        };
        emit_tool_end(ctx.observer, original, &outcome.result, duration_ms);
        (*slot, outcome)
    });
    for (slot, outcome) in futures::future::join_all(futures).await {
        slots[slot] = Some(outcome);
    }

    // Upstream emits the tool-result messages once every call finished, in
    // source order.
    let outcomes: Vec<ToolOutcome> = slots.into_iter().flatten().collect();
    for outcome in &outcomes {
        emit_tool_result_message(ctx.observer, &outcome.result);
    }
    ExecutedToolBatch::from_outcomes(outcomes)
}

/// The log message a tool result becomes.
pub(crate) fn tool_result_message(result: &ToolResult) -> Message {
    Message {
        role: Role::Tool,
        content: vec![Content::ToolResult(result.clone())],
        model: None,
    }
}

/// Emit the `message_start` / `message_end` pair of one tool result.
fn emit_tool_result_message(observer: Option<&EventObserver>, result: &ToolResult) {
    if let Some(observer) = observer {
        observer(AgentEvent::ToolResultMessage(tool_result_message(result)));
    }
}

async fn prepare_call(ctx: ToolBatchContext<'_>, call: &ToolCall) -> CallPreparation {
    prepare_tool_call(ctx.tools, ctx.executor, ctx.hooks, call, ctx.signal).await
}

/// Emit `ToolExecutionStart` for one call, with the arguments the model sent.
fn emit_tool_start(observer: Option<&EventObserver>, call: &ToolCall) {
    if let Some(observer) = observer {
        observer(AgentEvent::ToolExecutionStart {
            call: call.clone(),
            parent_tool_call_id: None,
        });
    }
}

/// Emit `ToolExecutionEnd` with the `execute()` duration of the call that just
/// finished (`0` when it never reached the executor). Every emitted
/// `ToolExecutionStart` gets a matching end.
fn emit_tool_end(
    observer: Option<&EventObserver>,
    call: &ToolCall,
    result: &ToolResult,
    duration_ms: Option<u64>,
) {
    if let Some(observer) = observer {
        observer(AgentEvent::ToolExecutionEnd {
            result: result.clone(),
            tool_name: call.name.clone(),
            duration_ms: duration_ms.unwrap_or(0),
            parent_tool_call_id: None,
        });
    }
}

/// Execute one prepared call and finalize it: dispatch to the executor,
/// convert executor-level failures into error results so the turn
/// continues, then let the `after_tool_call` hook rewrite the result (and
/// its `terminate` flag) exactly once. A failing hook replaces the result
/// with an error result. Wraps the dispatch in a `pi.harness.tool` span when
/// telemetry is installed.
///
/// Returns the outcome and the duration of `execute()` alone.
///
/// Tool *arguments* and *output* are deliberately never recorded in the span —
/// only the name, the call id and whether the execution produced an error.
async fn run_call(ctx: ToolBatchContext<'_>, call: &ToolCall) -> (ToolOutcome, Option<u64>) {
    let (mut outcome, duration_ms) = match ctx.telemetry {
        None => dispatch_tool(ctx.executor, call, ctx.signal).await,
        Some(parent) => {
            let options = SpanOptions::new(span_name::HARNESS_TOOL)
                .with_attribute(attribute_name::TOOL_NAME, call.name.clone())
                .with_attribute(attribute_name::TOOL_CALL_ID, call.id.clone());
            parent
                .start_span_with(options, |span| async move {
                    let (outcome, duration_ms) =
                        dispatch_tool(ctx.executor, call, ctx.signal).await;
                    span.set_attributes(tool_attributes(&outcome.result));
                    if outcome.result.is_error {
                        span.set_status(SpanStatus::error(
                            "ToolError",
                            "tool call produced an error result",
                        ));
                    }
                    Ok::<(ToolOutcome, Option<u64>), AgentError>((outcome, duration_ms))
                })
                .await
                .unwrap_or_else(|err| {
                    (
                        ToolOutcome::from(error_tool_result(call, err.to_string())),
                        None,
                    )
                })
        }
    };
    if let Err(message) = ctx
        .hooks
        .try_invoke_after_tool_call(call, &mut outcome.result, &mut outcome.terminate)
        .await
    {
        outcome = ToolOutcome::from(error_tool_result(call, message));
    }
    (outcome, duration_ms)
}

/// Dispatch one call and convert executor-level failures into error results.
/// The returned duration covers `execute()` only.
async fn dispatch_tool(
    executor: Option<&Arc<dyn ToolExecutor>>,
    call: &ToolCall,
    signal: &CancellationToken,
) -> (ToolOutcome, Option<u64>) {
    let Some(executor) = executor else {
        // Unreachable through `prepare_tool_call`, which fails the call as
        // unknown first; kept total rather than panicking.
        return (
            ToolOutcome::from(error_tool_result(
                call,
                format!("Tool {} not found", call.name),
            )),
            None,
        );
    };
    let started = Monotonic::now();
    let outcome = match executor.execute_with_outcome(call, signal.clone()).await {
        Ok(outcome) => outcome,
        Err(err) => ToolOutcome::from(error_tool_result(call, err.to_string())),
    };
    (outcome, Some(started.elapsed_ms()))
}

/// Monotonic timestamp used to measure one tool call's wall-clock duration.
///
/// Wraps [`std::time::Instant`] on native targets and falls back to
/// `js_sys::Date::now()` on `wasm32-unknown-unknown`, where `Instant::now`
/// panics because no monotonic clock source is available. The WASM fallback
/// is wall-clock and therefore only used for an *elapsed* reading, never for
/// ordering.
#[derive(Copy, Clone)]
struct Monotonic {
    #[cfg(not(target_arch = "wasm32"))]
    instant: std::time::Instant,
    #[cfg(target_arch = "wasm32")]
    millis: u64,
}

impl Monotonic {
    fn now() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Self {
                instant: std::time::Instant::now(),
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            Self {
                millis: js_sys::Date::now() as u64,
            }
        }
    }

    fn elapsed_ms(&self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.instant.elapsed().as_millis() as u64
        }
        #[cfg(target_arch = "wasm32")]
        {
            // Clamp to zero so a wall clock that runs slightly backwards
            // (e.g. an NTP correction) cannot surface as a huge duration.
            let now = js_sys::Date::now() as u64;
            now.saturating_sub(self.millis)
        }
    }
}
