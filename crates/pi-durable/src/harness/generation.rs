//! The built-in generation task: prepares the positional system prompt and tool loadout, requests the model,
//! retries, and classifies the response. Port of `harness/generation.ts`.
//!
//! Deferred provider responses (`poll` phase): the handle is kept as JSON; `HarnessModels::fetch_deferred` and
//! `cancel_deferred` default to unsupported because the Rust `pi-ai` has none.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use futures::FutureExt;
use parking_lot::Mutex;
use pi_chord::context::Context;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::agent::add_tools;
use super::compaction::{create_compaction, estimate_context, select_cut, CompactionInput};
use super::inbox::{apply_boundary, prepare_boundary, BoundaryAt, QueueModes};
use super::live::{
    end_run, read_live, settle_inputs, update_live, write_live, DeferredStatus, GenerationLive,
    LiveState, RetryStatus, RunState, ToolSlot,
};
use super::messages::{
    is_context_overflow, is_retryable_assistant_error, replay_sections, retry_delay_ms, role,
    stop_reason, tool_calls,
};
use super::models::StreamOptions;
use super::output::Progress;
use super::prompt::{plan_system_entries, render_sections};
use super::provider::ensure_provider_session_id;
use super::runtime::TaskRuntime;
use super::task::{define_task, state_of, NextTaskState, RunningTask, Task};
use super::tool::{append_tool_result, harness_error, tool_task, ToolTaskInput};
use super::types::{
    CompactionPolicy, CompactionReason, ContextView, HookHandlers, ModelRef, PromptInput,
    ToolControl, ToolExecutionMode, UserInput,
};
use super::usage::{record_usage, UsageBucket};
use crate::entries::{ASSISTANT_ENTRY_KIND, RESET_ENTRY_KIND, USER_ENTRY_KIND};
use crate::error::{Error, Result};
use crate::ids::{ConversationId, EntryId, SubmissionId, TaskId};
use crate::session::Tx;
use crate::types::{
    DraftHead, EntryDraft, EntryRecord, JoinPolicy, JsonObject, SubmissionSettlement, TaskOptions,
    TaskOutcome, TaskOutcomeError, TaskOwnership,
};

/// Checkpoint of a generation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "phase",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum GenerationCheckpoint {
    /// Render the prompt and loadout, then move to `request`.
    Prepare {
        /// Attempt number.
        attempt: u32,
        /// The blocking compaction this generation waited for.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compacted: Option<TaskId>,
        /// Error text of the overflow that started `compacted`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        overflow: Option<String>,
        /// Set when the blocking threshold started `compacted`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        threshold: Option<bool>,
    },
    /// Send the request.
    Request {
        /// Attempt number.
        attempt: u32,
        /// The blocking compaction.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compacted: Option<TaskId>,
        /// The model.
        model: ModelRef,
        /// The thinking level.
        thinking_level: String,
        /// The request options when preparation committed.
        stream_options: JsonObject,
        /// Newest entry included in the request.
        cutoff: EntryId,
    },
    /// Back off before the next attempt.
    Retry {
        /// Attempt number.
        attempt: u32,
        /// The blocking compaction.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compacted: Option<TaskId>,
        /// When the next attempt starts.
        until: u64,
    },
    /// Poll a provider-deferred response.
    Poll {
        /// Attempt number.
        attempt: u32,
        /// The blocking compaction.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compacted: Option<TaskId>,
        /// The model.
        model: ModelRef,
        /// Newest entry included in the request.
        cutoff: EntryId,
        /// The provider's deferred handle.
        handle: Value,
        /// When the poll runs.
        poll_at: u64,
    },
    /// Waiting on the round's tool tasks, which the generation owns.
    Tools {
        /// The tool-calling answer.
        assistant: EntryId,
        /// Tool tasks created so far, in call order.
        tools: Vec<TaskId>,
        /// Calls of a sequential round not started yet.
        pending: Vec<String>,
    },
}

/// Result of a generation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationResult {
    /// The final answer's entry.
    pub entry_id: EntryId,
}

static GENERATION_TASK: LazyLock<Task> = LazyLock::new(|| {
    define_task(
        "pi.generation",
        1,
        |_| {
            Ok(serde_json::to_value(GenerationCheckpoint::Prepare {
                attempt: 1,
                compacted: None,
                overflow: None,
                threshold: None,
            })?)
        },
        abort,
    )
    .phase("prepare", prepare)
    .phase("request", request)
    .phase("retry", retry)
    .phase("poll", poll)
    .phase("tools", tools)
    .build()
});

/// The built-in generation task definition.
pub fn generation_task() -> &'static Task {
    &GENERATION_TASK
}

fn queue_modes(runtime: &TaskRuntime) -> QueueModes {
    let settings = runtime.settings();
    QueueModes {
        steering_mode: settings.steering_mode,
        follow_up_mode: settings.follow_up_mode,
    }
}

/// Render the system prompt and tool loadout and append the positional `pi.system` entries they need, then move to
/// `request`. The agent and settings resolved here are fixed for this request.
async fn prepare(task: RunningTask, runtime: TaskRuntime, context: Context) -> Result<()> {
    let conversation_id = runtime.conversation_id();
    let agent = runtime.agent(&context).await?;
    let settings = runtime.settings();
    let model_ref = agent.model.clone();
    let thinking_level = agent.thinking_level.clone();
    let resolved = model_ref
        .as_ref()
        .and_then(|model| runtime.models().get_model(&model.provider, &model.model_id));
    let (Some(model_ref), Some(resolved)) = (model_ref, resolved) else {
        return fail_no_model(&runtime, agent.model.as_ref(), &context).await;
    };
    let GenerationCheckpoint::Prepare {
        attempt,
        compacted,
        overflow,
        threshold: blocked,
    } = state_of(&task)?
    else {
        return Err(Error::msg("generation prepare has another checkpoint"));
    };
    if let (Some(compacted), Some(overflow)) = (compacted, &overflow) {
        let outcome = runtime.outcomes(&[compacted], &context).await?.remove(0);
        let ok = matches!(&outcome, TaskOutcome::Completed { result } if result.get("entryId").is_some_and(|v| !v.is_null()));
        if !ok {
            return fail_model_error(&runtime, overflow, &context).await;
        }
    }
    // A threshold compaction that found nothing to compact or was declined leaves a request that may still fit. One
    // that failed left a context it judged too large.
    if let (Some(compacted), Some(true)) = (compacted, blocked) {
        let outcome = runtime.outcomes(&[compacted], &context).await?.remove(0);
        if !matches!(outcome, TaskOutcome::Completed { .. }) {
            return fail_model_error(&runtime, &compaction_failure(&outcome), &context).await;
        }
    }
    let view = runtime.context(conversation_id, &context, None).await?;
    let shown = replay_sections(&view.messages);
    let report_runtime = runtime.clone();
    let report = move |error: Error| {
        let _ = report_runtime.report(error);
    };
    let env = match runtime.env(&context).await {
        Ok(env) => env,
        Err(error) => {
            if context
                .abort_signal()
                .is_some_and(|signal| signal.is_aborted())
            {
                return Err(error);
            }
            report(error);
            None
        }
    };
    let input = PromptInput {
        conversation_id,
        agent: agent.clone(),
        env,
        shown: shown.clone(),
        read: runtime.session().clone(),
    };
    let desired = render_sections(&agent.sections, &input, &shown, &report, &context).await?;
    let entries = plan_system_entries(&view, &desired, &agent.tools, runtime.now()?);
    let threshold = if compacted.is_none() {
        let planned: Vec<Value> = entries
            .iter()
            .flat_map(|entry| entry.model.clone().unwrap_or_default())
            .collect();
        threshold_compaction(
            &view,
            &planned,
            resolved.context_window,
            &settings.compaction,
        )
    } else {
        None
    };
    if threshold == Some(Threshold::Blocking) {
        // Compact first and prepare again; the transcript is unchanged until the compaction appends.
        let task_id = runtime.task_id();
        return runtime
            .commit(
                move |tx, _| async move {
                    let child = create_compaction(
                        &tx,
                        conversation_id,
                        &CompactionInput {
                            reason: CompactionReason::Threshold,
                            instructions: None,
                        },
                        Some(task_id),
                    )
                    .await?;
                    let checkpoint = GenerationCheckpoint::Prepare {
                        attempt,
                        compacted: Some(child),
                        overflow: None,
                        threshold: Some(true),
                    };
                    Ok(Some(NextTaskState::waiting(
                        &checkpoint,
                        vec![child],
                        JoinPolicy::AllSettled,
                    )?))
                },
                &context,
            )
            .await;
    }
    let background = threshold == Some(Threshold::Background);
    let stream_options = settings.stream.clone();
    runtime
        .commit(
            move |tx, _| async move {
                let mut cutoff = tx
                    .scan_entries(&crate::types::EntryQuery::new(conversation_id), 1, None)
                    .await?
                    .items
                    .first()
                    .map(|e| e.id);
                for entry in entries {
                    cutoff = Some(tx.append_entry(conversation_id, entry).await?.id);
                }
                let Some(cutoff) = cutoff else {
                    return Err(Error::msg(format!(
                        "Conversation {conversation_id} has no entries to send"
                    )));
                };
                // Checked in this commit, so a compaction admitted during preparation counts.
                if background && read_live(&tx, conversation_id).await?.compactions.is_none() {
                    create_compaction(
                        &tx,
                        conversation_id,
                        &CompactionInput {
                            reason: CompactionReason::Threshold,
                            instructions: None,
                        },
                        None,
                    )
                    .await?;
                }
                let checkpoint = GenerationCheckpoint::Request {
                    attempt,
                    compacted,
                    model: model_ref,
                    thinking_level,
                    stream_options,
                    cutoff,
                };
                Ok(Some(NextTaskState::running(&checkpoint)?))
            },
            &context,
        )
        .await
}

async fn request(task: RunningTask, runtime: TaskRuntime, context: Context) -> Result<()> {
    let GenerationCheckpoint::Request {
        attempt,
        compacted,
        model: model_ref,
        thinking_level,
        stream_options,
        cutoff,
    } = state_of(&task)?
    else {
        return Err(Error::msg("generation request has another checkpoint"));
    };
    let conversation_id = runtime.conversation_id();
    runtime
        .commit_value(
            move |tx, _| async move {
                convert_partial(&tx, conversation_id).await?;
                update_live(&tx, conversation_id, |live| {
                    live.generation = Some(GenerationLive {
                        attempt,
                        message: None,
                        retry: None,
                        deferred: None,
                    });
                })
                .await
            },
            &context,
        )
        .await?;
    let Some(model) = runtime
        .models()
        .get_model(&model_ref.provider, &model_ref.model_id)
    else {
        return fail_no_model(&runtime, Some(&model_ref), &context).await;
    };
    let view = runtime
        .context(conversation_id, &context, Some(cutoff))
        .await?;
    let mut messages = view.messages.clone();
    for handlers in runtime.hook_handlers(&context).await? {
        if let HookHandlers::Generation(hooks) = handlers {
            let api = hook_api(&runtime);
            match hooks.before_request(&messages, &api, &context).await {
                Ok(Some(replaced)) => messages = replaced,
                Ok(None) => {}
                Err(error) => runtime.hook_failed(error)?,
            }
        }
    }
    let options = StreamOptions {
        extra: stream_options,
        session_id: Some(ensure_provider_session_id(&runtime, &context).await?),
        reasoning: if thinking_level == "off" {
            None
        } else {
            Some(thinking_level)
        },
        max_tokens: None,
        signal: Some(runtime.signal()),
    };
    let message = stream_response(&runtime, &model, &messages, &options, attempt, &context).await?;
    let request = Request {
        attempt,
        compacted,
        model: model_ref,
        cutoff,
        messages: Some(view.messages),
        poll_at: None,
    };
    classify(&runtime, request, message, &context).await
}

fn hook_api(runtime: &TaskRuntime) -> super::types::HookApi {
    super::types::HookApi {
        task_id: runtime.task_id(),
        conversation_id: runtime.conversation_id(),
        models: runtime.models(),
        runtime: runtime.clone(),
    }
}

async fn poll(task: RunningTask, runtime: TaskRuntime, context: Context) -> Result<()> {
    let GenerationCheckpoint::Poll {
        attempt,
        compacted,
        model: model_ref,
        cutoff,
        handle,
        poll_at,
    } = state_of(&task)?
    else {
        return Err(Error::msg("generation poll has another checkpoint"));
    };
    let Some(model) = runtime
        .models()
        .get_model(&model_ref.provider, &model_ref.model_id)
    else {
        return fail_no_model(&runtime, Some(&model_ref), &context).await;
    };
    runtime.sleep(poll_at, &context).await?;
    let message = runtime
        .models()
        .fetch_deferred(&model, &handle, Some(runtime.signal()))
        .await?;
    let request = Request {
        attempt,
        compacted,
        model: model_ref,
        cutoff,
        messages: None,
        poll_at: Some(poll_at),
    };
    classify(&runtime, request, message, &context).await
}

async fn retry(task: RunningTask, runtime: TaskRuntime, context: Context) -> Result<()> {
    let GenerationCheckpoint::Retry {
        attempt,
        compacted,
        until,
    } = state_of(&task)?
    else {
        return Err(Error::msg("generation retry has another checkpoint"));
    };
    runtime.sleep(until, &context).await?;
    let conversation_id = runtime.conversation_id();
    runtime
        .commit(
            move |tx, _| async move {
                update_live(&tx, conversation_id, |live| {
                    live.generation = Some(GenerationLive {
                        attempt: attempt + 1,
                        message: None,
                        retry: None,
                        deferred: None,
                    });
                })
                .await?;
                let checkpoint = GenerationCheckpoint::Prepare {
                    attempt: attempt + 1,
                    compacted,
                    overflow: None,
                    threshold: None,
                };
                Ok(Some(NextTaskState::running(&checkpoint)?))
            },
            &context,
        )
        .await
}

async fn tools(task: RunningTask, runtime: TaskRuntime, context: Context) -> Result<()> {
    let GenerationCheckpoint::Tools {
        assistant,
        tools,
        pending,
    } = state_of(&task)?
    else {
        return Err(Error::msg("generation tools has another checkpoint"));
    };
    let Some((next, rest)) = pending.split_first() else {
        return finish_tool_round(&runtime, assistant, &tools, &context).await;
    };
    // Sequential round: start the next call and wait for it.
    let next = next.clone();
    let rest = rest.to_vec();
    let conversation_id = runtime.conversation_id();
    let owner = runtime.task_id();
    runtime
        .commit(
            move |tx, _| async move {
                let mut live = read_live(&tx, conversation_id).await?;
                let task_id = create_tool_task(&tx, owner, assistant, &next).await?;
                if let Some(slot) = live
                    .tools
                    .iter_mut()
                    .flatten()
                    .find(|slot| slot.call_id == next && slot.task_id.is_none())
                {
                    slot.task_id = Some(task_id);
                }
                write_live(&tx, conversation_id, &live).await?;
                let mut started = tools;
                started.push(task_id);
                let checkpoint = GenerationCheckpoint::Tools {
                    assistant,
                    tools: started,
                    pending: rest,
                };
                Ok(Some(NextTaskState::waiting(
                    &checkpoint,
                    vec![task_id],
                    JoinPolicy::AllSettled,
                )?))
            },
            &context,
        )
        .await
}

async fn abort(task: RunningTask, runtime: TaskRuntime, context: Context) -> Result<()> {
    let checkpoint: GenerationCheckpoint = state_of(&task)?;
    let conversation_id = runtime.conversation_id();
    if let GenerationCheckpoint::Poll { model, handle, .. } = &checkpoint {
        if let Some(model) = runtime.models().get_model(&model.provider, &model.model_id) {
            if let Err(error) = runtime
                .models()
                .cancel_deferred(&model, handle, Some(runtime.signal()))
                .await
            {
                runtime.report(error)?;
            }
        }
    }
    // Runs after the round's tool tasks are terminal; calls never started get `aborted` results.
    let unstarted = match &checkpoint {
        GenerationCheckpoint::Tools {
            assistant, pending, ..
        } => read_calls(&runtime, *assistant, pending, &context).await?,
        _ => Vec::new(),
    };
    let task_id = runtime.task_id();
    let now = runtime.now()?;
    runtime
        .commit(
            move |tx, _| async move {
                convert_partial(&tx, conversation_id).await?;
                for call in &unstarted {
                    let name = super::messages::call_name(call).to_owned();
                    let result = harness_error("aborted", &format!("Tool {name} was aborted"));
                    append_tool_result(&tx, conversation_id, call, &result, now, None).await?;
                }
                let inputs =
                    update_live(&tx, conversation_id, |live| end_run(live, task_id)).await?;
                settle_inputs(
                    &tx,
                    &inputs,
                    &SubmissionSettlement::Unanswered {
                        reason: "aborted".to_owned(),
                        detail: None,
                    },
                )?;
                Ok(Some(NextTaskState::aborted(None)))
            },
            &context,
        )
        .await
}

/// The calls `call_ids` of the assistant entry, in the given order.
async fn read_calls(
    runtime: &TaskRuntime,
    assistant: EntryId,
    call_ids: &[String],
    context: &Context,
) -> Result<Vec<Value>> {
    let entry = runtime
        .entry_of(ASSISTANT_ENTRY_KIND, assistant, context)
        .await?;
    let message = entry
        .and_then(|entry| entry.model)
        .and_then(|model| model.into_iter().next());
    let calls = message
        .filter(|message| role(message) == "assistant")
        .map(|message| tool_calls(&message))
        .unwrap_or_default();
    Ok(call_ids
        .iter()
        .filter_map(|id| {
            calls
                .iter()
                .find(|call| super::messages::call_id(call) == id)
                .cloned()
        })
        .collect())
}

/// A tool task for call `call_id`, owned by the generation.
async fn create_tool_task(
    tx: &Tx,
    owner: TaskId,
    assistant: EntryId,
    call_id: &str,
) -> Result<TaskId> {
    let input = ToolTaskInput::Model {
        assistant,
        call_id: call_id.to_owned(),
    };
    tx.create_task(
        tool_task(),
        serde_json::to_value(input)?,
        TaskOptions::new(TaskOwnership::Task(owner)),
    )
    .await
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Threshold {
    Blocking,
    Background,
}

/// Which threshold compaction preparation starts before its request: `Blocking` above `contextWindow -
/// reserveTokens`, `Background` above the background threshold, and only when range selection finds a cut.
fn threshold_compaction(
    view: &ContextView,
    planned: &[Value],
    context_window: u64,
    policy: &CompactionPolicy,
) -> Option<Threshold> {
    if !policy.enabled || context_window == 0 {
        return None;
    }
    let tokens = estimate_context(view, planned);
    let blocking = context_window.saturating_sub(policy.reserve_tokens);
    let background = blocking.saturating_sub(policy.background_tokens);
    let over = if tokens > blocking {
        Threshold::Blocking
    } else if policy.background_tokens > 0 && tokens > background {
        Threshold::Background
    } else {
        return None;
    };
    select_cut(view, policy.keep_recent_tokens)?;
    Some(over)
}

/// Error text for a generation whose blocking compaction ended without completing.
fn compaction_failure(outcome: &TaskOutcome) -> String {
    match outcome {
        TaskOutcome::Failed { error, .. } | TaskOutcome::Faulted { error } => {
            format!("Compaction failed: {}", error.message)
        }
        TaskOutcome::Orphaned { reason } => format!("Compaction failed: {reason}"),
        _ => "Compaction was aborted".to_owned(),
    }
}

fn failed_outcome(message: String, reason: &str) -> NextTaskState {
    NextTaskState::Terminal {
        outcome: TaskOutcome::Failed {
            error: TaskOutcomeError {
                message,
                detail: Some(json!({"reason": reason})),
            },
            result: None,
        },
    }
}

/// Settle the run's inputs `unanswered` with `model_error` and fail with `text`.
async fn fail_model_error(runtime: &TaskRuntime, text: &str, context: &Context) -> Result<()> {
    let conversation_id = runtime.conversation_id();
    let task_id = runtime.task_id();
    let text = text.to_owned();
    runtime
        .commit(
            move |tx, _| async move {
                let inputs =
                    update_live(&tx, conversation_id, |live| end_run(live, task_id)).await?;
                settle_inputs(
                    &tx,
                    &inputs,
                    &SubmissionSettlement::Unanswered {
                        reason: "model_error".to_owned(),
                        detail: Some(Value::String(text.clone())),
                    },
                )?;
                Ok(Some(failed_outcome(text, "model_error")))
            },
            context,
        )
        .await
}

/// Settle the run's inputs `unanswered` with `no_model` and fail.
async fn fail_no_model(
    runtime: &TaskRuntime,
    model: Option<&ModelRef>,
    context: &Context,
) -> Result<()> {
    let message = match model {
        None => "No model is configured".to_owned(),
        Some(model) => format!(
            "Model {}/{} is not available",
            model.provider, model.model_id
        ),
    };
    let conversation_id = runtime.conversation_id();
    let task_id = runtime.task_id();
    runtime
        .commit(
            move |tx, _| async move {
                let inputs =
                    update_live(&tx, conversation_id, |live| end_run(live, task_id)).await?;
                settle_inputs(
                    &tx,
                    &inputs,
                    &SubmissionSettlement::Unanswered {
                        reason: "no_model".to_owned(),
                        detail: None,
                    },
                )?;
                Ok(Some(failed_outcome(message, "no_model")))
            },
            context,
        )
        .await
}

/// Append a committed partial left by an interrupted, aborted, faulted, or orphaned attempt as an aborted assistant
/// entry; the caller replaces or removes `generation`.
pub async fn convert_partial(tx: &Tx, conversation_id: ConversationId) -> Result<()> {
    let live = read_live(tx, conversation_id).await?;
    let Some(mut message) = live.generation.and_then(|generation| generation.message) else {
        return Ok(());
    };
    message["stopReason"] = json!("aborted");
    append_assistant(tx, conversation_id, &message).await?;
    Ok(())
}

/// Stream one request and return the terminal message. Partials commit as trailing writes at most every
/// `progress.partialIntervalMs` with one commit in flight; the throttle stops and awaits that commit before
/// returning, so no stale partial lands after the outcome.
async fn stream_response(
    runtime: &TaskRuntime,
    model: &super::models::ModelInfo,
    messages: &[Value],
    options: &StreamOptions,
    attempt: u32,
    context: &Context,
) -> Result<Value> {
    let interval = runtime.settings().progress.partial_interval_ms;
    let pending: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let conversation_id = runtime.conversation_id();
    let progress = {
        let pending = pending.clone();
        let runtime = runtime.clone();
        let context = context.clone();
        let report_runtime = runtime.clone();
        Progress::new(
            move || {
                let pending = pending.clone();
                let runtime = runtime.clone();
                let context = context.clone();
                async move {
                    let Some(partial) = pending.lock().take() else {
                        return Ok(0);
                    };
                    runtime
                        .commit_value(
                            move |tx, _| async move {
                                update_live(&tx, conversation_id, |live| {
                                    live.generation
                                        .get_or_insert_with(|| GenerationLive {
                                            attempt,
                                            message: None,
                                            retry: None,
                                            deferred: None,
                                        })
                                        .message = Some(partial);
                                })
                                .await
                            },
                            &context,
                        )
                        .await?;
                    Ok(0)
                }
                .boxed()
            },
            move |error| {
                // Failures after an abort mark or close are expected; the committed state stays consistent.
                if !report_runtime.signal().is_aborted() {
                    let _ = report_runtime.report(error.clone());
                }
            },
            interval,
        )
    };
    let sink_progress = progress.clone();
    let sink_pending = pending.clone();
    let result = runtime
        .models()
        .stream(model, messages, options, &move |partial: &Value| {
            // A partial without content shows nothing.
            if partial
                .get("content")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
            {
                return;
            }
            *sink_pending.lock() = Some(partial.clone());
            sink_progress.mark();
        })
        .await;
    for waiter in progress.stop().await {
        let _ = waiter.send(Ok(()));
    }
    result
}

/// What classification needs from the request that produced a message.
struct Request {
    attempt: u32,
    compacted: Option<TaskId>,
    model: ModelRef,
    cutoff: EntryId,
    /// Committed model context through `cutoff`, when the phase already derived it.
    messages: Option<Vec<Value>>,
    /// Set when the message came from polling, so a still deferred result polls strictly later.
    poll_at: Option<u64>,
}

const DEFAULT_POLL_AFTER_MS: u64 = 5000;

/// Classify a terminal provider message in one commit that also clears the partial.
async fn classify(
    runtime: &TaskRuntime,
    request: Request,
    message: Value,
    context: &Context,
) -> Result<()> {
    // An abort mark or close: the abort invocation or the reopened run handles the committed state.
    if runtime.signal().is_aborted() {
        return Err(Error::msg("Generation was aborted"));
    }
    let conversation_id = runtime.conversation_id();
    let Request {
        attempt,
        compacted,
        cutoff,
        ..
    } = &request;
    let (attempt, compacted, cutoff) = (*attempt, *compacted, *cutoff);
    let stop = stop_reason(&message).to_owned();
    if stop == "deferred" {
        if let Some(handle) = message
            .get("deferred")
            .filter(|handle| handle.is_object())
            .cloned()
        {
            let after = handle
                .get("pollAfterMs")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_POLL_AFTER_MS);
            let mut poll_at = runtime.now()? + after;
            if let Some(previous) = request.poll_at {
                poll_at = poll_at.max(previous + 1);
            }
            let model = request.model.clone();
            return runtime
                .commit(
                    move |tx, _| async move {
                        update_live(&tx, conversation_id, |live| {
                            live.generation = Some(GenerationLive {
                                attempt,
                                deferred: Some(DeferredStatus { poll_at }),
                                ..Default::default()
                            });
                        })
                        .await?;
                        let checkpoint = GenerationCheckpoint::Poll {
                            attempt,
                            compacted,
                            model,
                            cutoff,
                            handle,
                            poll_at,
                        };
                        Ok(Some(NextTaskState::running(&checkpoint)?))
                    },
                    context,
                )
                .await;
        }
    }
    for handlers in runtime.hook_handlers(context).await? {
        if let HookHandlers::Generation(hooks) = handlers {
            if let Err(error) = hooks
                .after_response(&message, &hook_api(runtime), context)
                .await
            {
                runtime.hook_failed(error)?;
            }
        }
    }
    let calls = tool_calls(&message);
    if stop == "toolUse" && !calls.is_empty() {
        return start_tool_round(runtime, request, message, calls, context).await;
    }
    if matches!(stop.as_str(), "stop" | "length" | "toolUse") {
        return answer(runtime, message, context).await;
    }
    // The retry and compaction policies govern the next attempt, so they are read now rather than pinned.
    let settings = runtime.settings();
    let overflow = stop == "error" && is_context_overflow(&message);
    if overflow && compacted.is_none() && settings.compaction.enabled {
        let view = runtime
            .context(conversation_id, context, Some(cutoff))
            .await?;
        if select_cut(&view, settings.compaction.keep_recent_tokens).is_some() {
            let text = message
                .get("errorMessage")
                .and_then(Value::as_str)
                .unwrap_or("Context overflow")
                .to_owned();
            let task_id = runtime.task_id();
            return runtime
                .commit(
                    move |tx, _| async move {
                        append_assistant(&tx, conversation_id, &message).await?;
                        update_live(&tx, conversation_id, |live| live.generation = None).await?;
                        let child = create_compaction(
                            &tx,
                            conversation_id,
                            &CompactionInput {
                                reason: CompactionReason::Overflow,
                                instructions: None,
                            },
                            Some(task_id),
                        )
                        .await?;
                        let checkpoint = GenerationCheckpoint::Prepare {
                            attempt,
                            compacted: Some(child),
                            overflow: Some(text),
                            threshold: None,
                        };
                        Ok(Some(NextTaskState::waiting(
                            &checkpoint,
                            vec![child],
                            JoinPolicy::AllSettled,
                        )?))
                    },
                    context,
                )
                .await;
        }
    }
    let policy = settings.retry.clone();
    // An overflow is never retried: only a compaction can make the next request fit.
    let retry = stop == "error"
        && !overflow
        && is_retryable_assistant_error(&message)
        && policy.enabled
        && attempt <= policy.max_retries;
    let until = if retry {
        runtime.now()? + retry_delay_ms(policy.base_delay_ms, policy.max_agent_delay_ms, attempt)
    } else {
        0
    };
    let task_id = runtime.task_id();
    runtime
        .commit(
            move |tx, _| async move {
                append_assistant(&tx, conversation_id, &message).await?;
                let error_text = message
                    .get("errorMessage")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if retry {
                    update_live(&tx, conversation_id, |live| {
                        live.generation = Some(GenerationLive {
                            attempt,
                            message: None,
                            retry: Some(RetryStatus {
                                at: until,
                                error: error_text.clone(),
                            }),
                            deferred: None,
                        });
                    })
                    .await?;
                    let checkpoint = GenerationCheckpoint::Retry {
                        attempt,
                        compacted,
                        until,
                    };
                    return Ok(Some(NextTaskState::running(&checkpoint)?));
                }
                let text = message
                    .get("errorMessage")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("Model response ended with stop reason {stop}"));
                let inputs =
                    update_live(&tx, conversation_id, |live| end_run(live, task_id)).await?;
                settle_inputs(
                    &tx,
                    &inputs,
                    &SubmissionSettlement::Unanswered {
                        reason: "model_error".to_owned(),
                        detail: Some(Value::String(text.clone())),
                    },
                )?;
                Ok(Some(failed_outcome(text, "model_error")))
            },
            context,
        )
        .await
}

/// A final answer; the final boundary places queued items. The first `on_yield` continuation appends a user message
/// and hands the run to a successor generation, but only when the boundary selected no user item and no reset.
/// Otherwise the run's inputs settle `done`, and selected user items start the next run.
async fn answer(runtime: &TaskRuntime, message: Value, context: &Context) -> Result<()> {
    let mut continuation: Option<UserInput> = None;
    for handlers in runtime.hook_handlers(context).await? {
        if let HookHandlers::Generation(hooks) = handlers {
            if continuation.is_some() {
                continue;
            }
            match hooks.on_yield(&message, &hook_api(runtime), context).await {
                Ok(next) => continuation = next,
                Err(error) => runtime.hook_failed(error)?,
            }
        }
    }
    let conversation_id = runtime.conversation_id();
    let task_id = runtime.task_id();
    let now = runtime.now()?;
    let settings_runtime = runtime.clone();
    runtime
        .commit(
            move |tx, _| async move {
                // Queue modes are read on the Session line, when the boundary is decided.
                let mut boundary =
                    prepare_boundary(&tx, conversation_id, queue_modes(&settings_runtime)).await?;
                let mut live = read_live(&tx, conversation_id).await?;
                let entry = append_assistant(&tx, conversation_id, &message).await?;
                let result = NextTaskState::completed(&GenerationResult { entry_id: entry.id })?;
                let applied = apply_boundary(&tx, &mut boundary, BoundaryAt::Final, now).await?;
                if let (Some(continuation), true, false) =
                    (&continuation, applied.users.is_empty(), applied.reset)
                {
                    let mut draft = EntryDraft::new(USER_ENTRY_KIND);
                    draft.model = Some(vec![
                        json!({"role": "user", "content": continuation, "timestamp": now}),
                    ]);
                    tx.append_entry(conversation_id, draft).await?;
                    let next = create_generation(&tx, conversation_id).await?;
                    hand_over(&mut live, task_id, next);
                    live.generation = None;
                    write_live(&tx, conversation_id, &live).await?;
                    return Ok(Some(result));
                }
                let inputs = end_run(&mut live, task_id);
                settle_inputs(
                    &tx,
                    &inputs,
                    &SubmissionSettlement::Done { answer: entry.id },
                )?;
                if !applied.users.is_empty() {
                    start_run_in(&tx, conversation_id, &mut live, applied.users).await?;
                }
                write_live(&tx, conversation_id, &live).await?;
                Ok(Some(result))
            },
            context,
        )
        .await
}

/// Append the tool-calling answer and start its tool round in one commit. A call to a tool the request did not offer
/// gets its `tool_unavailable` result here; every other call gets a tool task owned by the generation, only the
/// first one now when the round is sequential. The generation then waits for them in its `tools` phase.
async fn start_tool_round(
    runtime: &TaskRuntime,
    request: Request,
    message: Value,
    calls: Vec<Value>,
    context: &Context,
) -> Result<()> {
    let conversation_id = runtime.conversation_id();
    let messages = match request.messages {
        Some(messages) => messages,
        None => {
            runtime
                .context(conversation_id, context, Some(request.cutoff))
                .await?
                .messages
        }
    };
    let offered: std::collections::HashSet<String> = super::prompt::current_tool_names(&messages)
        .into_iter()
        .collect();
    // Read as the round starts; a tool is resolved as its tool task resolves it.
    let agent_tools = runtime.agent(context).await?.tools;
    let sequential = runtime.settings().tool_execution == ToolExecutionMode::Sequential
        || calls.iter().any(|call| {
            let name = super::messages::call_name(call);
            offered.contains(name)
                && agent_tools
                    .iter()
                    .find(|tool| tool.name == name)
                    .and_then(|tool| tool.execution_mode)
                    == Some(ToolExecutionMode::Sequential)
        });
    let owner = runtime.task_id();
    let now = runtime.now()?;
    runtime
        .commit(
            move |tx, _| async move {
                let mut live = read_live(&tx, conversation_id).await?;
                let entry = append_assistant(&tx, conversation_id, &message).await?;
                let mut slots: Vec<ToolSlot> = Vec::new();
                let mut started: Vec<TaskId> = Vec::new();
                let mut pending: Vec<String> = Vec::new();
                for call in &calls {
                    let id = super::messages::call_id(call).to_owned();
                    let name = super::messages::call_name(call).to_owned();
                    if !offered.contains(&name) {
                        let unavailable = harness_error(
                            "tool_unavailable",
                            &format!("Tool {name} is not available"),
                        );
                        let result =
                            append_tool_result(&tx, conversation_id, call, &unavailable, now, None)
                                .await?;
                        slots.push(ToolSlot {
                            call_id: id,
                            name,
                            status: "done".into(),
                            entry: Some(result.id),
                            ..Default::default()
                        });
                        continue;
                    }
                    if sequential && !started.is_empty() {
                        pending.push(id.clone());
                        slots.push(ToolSlot {
                            call_id: id,
                            name,
                            status: "pending".into(),
                            ..Default::default()
                        });
                        continue;
                    }
                    let task_id = create_tool_task(&tx, owner, entry.id, &id).await?;
                    started.push(task_id);
                    slots.push(ToolSlot {
                        call_id: id,
                        name,
                        status: "pending".into(),
                        task_id: Some(task_id),
                        ..Default::default()
                    });
                }
                live.generation = None;
                live.tools = Some(slots);
                write_live(&tx, conversation_id, &live).await?;
                let checkpoint = GenerationCheckpoint::Tools {
                    assistant: entry.id,
                    tools: started.clone(),
                    pending,
                };
                Ok(Some(NextTaskState::waiting(
                    &checkpoint,
                    started,
                    JoinPolicy::AllSettled,
                )?))
            },
            context,
        )
        .await
}

/// The round's tools are terminal: apply their controls and either end the run at the final boundary (`terminate`,
/// `handoff`, or a queued reset) or hand it to the next generation at the `postTools` boundary.
async fn finish_tool_round(
    runtime: &TaskRuntime,
    assistant: EntryId,
    tools: &[TaskId],
    context: &Context,
) -> Result<()> {
    let conversation_id = runtime.conversation_id();
    let outcomes = runtime.outcomes(tools, context).await?;
    let mut controls: HashMap<TaskId, Option<ToolControl>> = HashMap::new();
    let mut ordered: Vec<Option<ToolControl>> = Vec::new();
    for (id, outcome) in tools.iter().zip(outcomes) {
        // Every result a generation's round reads is a model-issued call's.
        let control = match outcome {
            TaskOutcome::Completed { result }
                if result.get("kind").and_then(Value::as_str) != Some("nested") =>
            {
                result
                    .get("control")
                    .and_then(|control| serde_json::from_value::<ToolControl>(control.clone()).ok())
            }
            _ => None,
        };
        controls.insert(*id, control.clone());
        ordered.push(control);
    }
    let live = runtime
        .snapshot_as::<LiveState>(super::live::live_doc(), conversation_id, context)
        .await?
        .unwrap_or_default();
    let slots = live.tools.unwrap_or_default();
    let results: Vec<EntryId> = slots.iter().filter_map(|slot| slot.entry).collect();
    for handlers in runtime.hook_handlers(context).await? {
        if let HookHandlers::Generation(hooks) = handlers {
            if let Err(error) = hooks
                .after_tools(assistant, &results, &hook_api(runtime), context)
                .await
            {
                runtime.hook_failed(error)?;
            }
        }
    }
    // Every call of the round, including those answered without a task, must ask to terminate.
    let terminate = !slots.is_empty()
        && slots.iter().all(|slot| {
            slot.task_id.is_some_and(|id| {
                controls
                    .get(&id)
                    .and_then(Option::as_ref)
                    .is_some_and(|control| control.terminate)
            })
        });
    let added: Vec<String> = ordered
        .iter()
        .flatten()
        .flat_map(|control| control.add_tools.clone())
        .collect();
    // The last handoff in call order wins.
    let handoff = ordered
        .iter()
        .flatten()
        .rev()
        .find_map(|control| control.handoff.clone());
    let task_id = runtime.task_id();
    let now = runtime.now()?;
    let settings_runtime = runtime.clone();
    runtime
        .commit(
            move |tx, _| async move {
                // Queue modes are read on the Session line, when the boundary is decided.
                let mut boundary =
                    prepare_boundary(&tx, conversation_id, queue_modes(&settings_runtime)).await?;
                if !added.is_empty() {
                    add_tools(&tx, conversation_id, &added).await?;
                }
                let mut live = read_live(&tx, conversation_id).await?;
                if terminate || handoff.is_some() {
                    if let Some(handoff) = &handoff {
                        let mut draft = EntryDraft::new(RESET_ENTRY_KIND);
                        draft.head = Some(DraftHead::SelfEntry);
                        draft.model = Some(vec![
                            json!({"role": "user", "content": handoff, "timestamp": now}),
                        ]);
                        let entry = tx.append_entry(conversation_id, draft).await?;
                        boundary.head = Some(entry.id);
                    }
                    let applied =
                        apply_boundary(&tx, &mut boundary, BoundaryAt::Final, now).await?;
                    let inputs = end_run(&mut live, task_id);
                    settle_inputs(
                        &tx,
                        &inputs,
                        &SubmissionSettlement::Done { answer: assistant },
                    )?;
                    if !applied.users.is_empty() {
                        start_run_in(&tx, conversation_id, &mut live, applied.users).await?;
                    }
                } else {
                    let applied =
                        apply_boundary(&tx, &mut boundary, BoundaryAt::PostTools, now).await?;
                    if applied.reset {
                        // The queued reset cut the run's context before an answer.
                        let inputs = end_run(&mut live, task_id);
                        settle_inputs(
                            &tx,
                            &inputs,
                            &SubmissionSettlement::Unanswered {
                                reason: "reset".to_owned(),
                                detail: None,
                            },
                        )?;
                        if !applied.users.is_empty() {
                            start_run_in(&tx, conversation_id, &mut live, applied.users).await?;
                        }
                    } else {
                        live.tools = None;
                        live.nested_tools = None;
                        if let Some(run) = live.run.as_mut().filter(|run| run.task_id == task_id) {
                            run.inputs.extend(applied.users);
                        }
                        let next = create_generation(&tx, conversation_id).await?;
                        hand_over(&mut live, task_id, next);
                    }
                }
                write_live(&tx, conversation_id, &live).await?;
                Ok(Some(NextTaskState::completed(&GenerationResult {
                    entry_id: assistant,
                })?))
            },
            context,
        )
        .await
}

/// Append a provider result and add its usage to `pi.usage` in the same commit.
/// REMINDER: every built-in writer of assistant entries goes through here, so the usage ledger stays complete.
pub async fn append_assistant(
    tx: &Tx,
    conversation_id: ConversationId,
    message: &Value,
) -> Result<EntryRecord> {
    let key = format!(
        "{}/{}",
        message
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or(""),
        message.get("model").and_then(Value::as_str).unwrap_or("")
    );
    let usage = message
        .get("usage")
        .cloned()
        .unwrap_or_else(super::messages::zero_usage);
    record_usage(tx, conversation_id, UsageBucket::Models, &key, &usage).await?;
    let mut draft = EntryDraft::new(ASSISTANT_ENTRY_KIND);
    draft.model = Some(vec![message.clone()]);
    tx.append_entry(conversation_id, draft).await
}

/// Start a run for `inputs`, placed input submissions: a new generation takes `pi.live.run`.
pub async fn start_run(
    tx: &Tx,
    conversation_id: ConversationId,
    inputs: Vec<SubmissionId>,
) -> Result<()> {
    let mut live = read_live(tx, conversation_id).await?;
    start_run_in(tx, conversation_id, &mut live, inputs).await?;
    write_live(tx, conversation_id, &live).await
}

/// [`start_run`] on a `pi.live` value the caller writes back.
pub async fn start_run_in(
    tx: &Tx,
    conversation_id: ConversationId,
    live: &mut LiveState,
    inputs: Vec<SubmissionId>,
) -> Result<()> {
    live.run = Some(RunState {
        task_id: create_generation(tx, conversation_id).await?,
        inputs,
    });
    Ok(())
}

/// A generation owned by its conversation.
async fn create_generation(tx: &Tx, conversation_id: ConversationId) -> Result<TaskId> {
    let mut options = TaskOptions::new(TaskOwnership::Conversation);
    options.conversation_id = Some(conversation_id);
    tx.create_task(generation_task(), json!({}), options).await
}

/// Hand run control from `from` to `to`; the run's inputs move with it.
pub fn hand_over(live: &mut LiveState, from: TaskId, to: TaskId) {
    if let Some(run) = live.run.as_mut().filter(|run| run.task_id == from) {
        run.task_id = to;
    }
}
