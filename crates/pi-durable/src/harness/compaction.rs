//! The built-in compaction task: select an old prefix of the model context, summarize it, and place a summary entry
//! whose `head` is the first kept entry. Port of `harness/compaction.ts`.
//!
//! A compaction the generation owns blocks it and appends directly; a conversation-owned one places its summary
//! through a write submission.

use std::sync::LazyLock;

use pi_chord::context::Context;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::context::order_tool_results;
use super::inbox::QueueModes;
use super::live::{
    add_compaction_status, compaction_status, fail_compaction_status, remove_compaction_status,
    update_live, CompactionStatus, RetryStatus,
};
use super::messages::{
    calculate_context_tokens, estimate_message_tokens, is_retryable_assistant_error,
    retry_delay_ms, role, stop_reason,
};
use super::models::StreamOptions;
use super::provider::ensure_provider_session_id;
use super::runtime::TaskRuntime;
use super::submissions::admit_submission;
use super::task::{define_task, input_of, state_of, NextTaskState, RunningTask, Task};
use super::types::{
    CompactionDecision, CompactionPlan, CompactionReason, CompactionResult, ContextView, HookApi,
    HookHandlers, ModelRef, SubmissionDraft, WriteSubmissionDraft,
};
use super::usage::{record_usage, UsageBucket};
use crate::entries::COMPACTION_ENTRY_KIND;
use crate::error::Result;
use crate::ids::{ConversationId, EntryId, TaskId};
use crate::session::Tx;
use crate::types::{
    DraftHead, EntryDraft, JsonObject, TaskOptions, TaskOutcome, TaskOutcomeError, TaskOwnership,
    TaskRecord,
};

/// Input of a compaction task.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionInput {
    /// Why it runs.
    pub reason: CompactionReason,
    /// Manual instructions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

/// The pinned summarization request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryRequest {
    /// Attempt number.
    pub attempt: u32,
    /// The model.
    pub model: ModelRef,
    /// The thinking level.
    pub thinking_level: String,
    /// Curated request options.
    pub stream_options: JsonObject,
    /// Output token limit.
    pub max_tokens: u64,
    /// Newest entry of the context the range was selected from.
    pub tail: EntryId,
    /// First entry kept verbatim; the summary's `head`.
    pub first_kept: EntryId,
}

/// Checkpoint of a compaction task.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "lowercase")]
pub enum CompactionCheckpoint {
    /// Choose the range.
    Select,
    /// Request the summary.
    Summarize(SummaryRequest),
    /// Back off before the next attempt.
    Retry {
        /// When the next attempt starts.
        until: u64,
        /// The pinned request.
        #[serde(flatten)]
        request: SummaryRequest,
    },
}

/// Longest tool result text a serialized summary source keeps.
const TOOL_RESULT_MAX_CHARS: usize = 2000;

const SUMMARY_PREFIX: &str = "The conversation history before this point was compacted into the following summary:\n\n<summary>\n";
const SUMMARY_SUFFIX: &str = "\n</summary>";

const SUMMARIZATION_SYSTEM_PROMPT: &str = "You are a context summarization assistant. Your task is to read a conversation between a user and an AI assistant, then produce a structured summary following the exact format specified.\n\nDo NOT continue the conversation. Do NOT respond to any questions in the conversation. ONLY output the structured summary.";

const SUMMARIZATION_PROMPT: &str = "The messages above are a conversation to summarize. Create a structured context checkpoint summary that another LLM will use to continue the work. If the conversation starts with an earlier summary, preserve its information and fold the newer messages into it.

Use this EXACT format:

## Goal
[What is the user trying to accomplish? Can be multiple items if the session covers different tasks.]

## Constraints & Preferences
- [Any constraints, preferences, or requirements mentioned by user]
- [Or \"(none)\" if none were mentioned]

## Progress
### Done
- [x] [Completed tasks/changes]

### In Progress
- [ ] [Current work]

### Blocked
- [Issues preventing progress, if any]

## Key Decisions
- **[Decision]**: [Brief rationale]

## Next Steps
1. [Ordered list of what should happen next]

## Critical Context
- [Any data, examples, or references needed to continue]
- [Or \"(none)\" if not applicable]

Keep each section concise. Preserve exact file paths, function names, and error messages.";

static COMPACTION_TASK: LazyLock<Task> = LazyLock::new(|| {
    define_task(
        "pi.compaction",
        1,
        |_| Ok(serde_json::to_value(CompactionCheckpoint::Select)?),
        |_task, runtime, context| async move {
            let conversation_id = runtime.conversation_id();
            let task_id = runtime.task_id();
            runtime
                .commit(
                    move |tx, _| async move {
                        update_live(&tx, conversation_id, |live| {
                            remove_compaction_status(live, task_id)
                        })
                        .await?;
                        Ok(Some(NextTaskState::aborted(None)))
                    },
                    &context,
                )
                .await
        },
    )
    .phase("select", select)
    .phase("summarize", summarize)
    .phase("retry", retry)
    .build()
});

/// The built-in compaction task definition.
pub fn compaction_task() -> &'static Task {
    &COMPACTION_TASK
}

fn hook_api(runtime: &TaskRuntime) -> HookApi {
    HookApi {
        task_id: runtime.task_id(),
        conversation_id: runtime.conversation_id(),
        models: runtime.models(),
        runtime: runtime.clone(),
    }
}

async fn select(task: RunningTask, runtime: TaskRuntime, context: Context) -> Result<()> {
    let conversation_id = runtime.conversation_id();
    let input: CompactionInput = input_of(&task)?;
    let agent = runtime.agent(&context).await?;
    let settings = runtime.settings();
    let model_ref = agent.model.clone();
    let model = model_ref
        .as_ref()
        .and_then(|model| runtime.models().get_model(&model.provider, &model.model_id));
    let (Some(model_ref), Some(model)) = (model_ref, model) else {
        return fail_no_model(&runtime, agent.model.as_ref(), &context).await;
    };
    let policy = settings.compaction.clone();
    let view = runtime.context(conversation_id, &context, None).await?;
    let Some(cut) = select_cut(&view, policy.keep_recent_tokens) else {
        return complete(&runtime, &context).await;
    };
    let first_kept = view.entries[cut].id;
    let plan = CompactionPlan {
        reason: input.reason,
        entries: view.entries[..cut].to_vec(),
        messages: summarized_messages(&view, cut),
        first_kept,
        instructions: input.instructions.clone(),
    };
    let mut decision: Option<CompactionDecision> = None;
    for handlers in runtime.hook_handlers(&context).await? {
        if let HookHandlers::Compaction(hooks) = handlers {
            if decision.is_none() {
                // A throwing hook is reported and skipped, unless the invocation was signalled.
                match hooks
                    .before_compact(&plan, &hook_api(&runtime), &context)
                    .await
                {
                    Ok(found) => decision = found,
                    Err(error) => runtime.hook_failed(error)?,
                }
            }
        }
    }
    match decision {
        Some(CompactionDecision::Decline) => return complete(&runtime, &context).await,
        Some(CompactionDecision::Summary(summary)) => {
            return place(&runtime, first_kept, summary, &context).await
        }
        None => {}
    }
    let max_tokens = {
        let limit = (0.8 * policy.reserve_tokens as f64).floor() as u64;
        if model.max_tokens > 0 {
            limit.min(model.max_tokens)
        } else {
            limit
        }
    };
    let request = SummaryRequest {
        attempt: 1,
        model: model_ref,
        thinking_level: agent.thinking_level.clone(),
        stream_options: settings.stream.clone(),
        max_tokens,
        tail: view
            .entries
            .iter()
            .map(|entry| entry.id)
            .fold(first_kept, |tail, id| tail.max(id)),
        first_kept,
    };
    runtime
        .commit(
            move |_, _| async move {
                Ok(Some(NextTaskState::running(
                    &CompactionCheckpoint::Summarize(request),
                )?))
            },
            &context,
        )
        .await
}

async fn summarize(task: RunningTask, runtime: TaskRuntime, context: Context) -> Result<()> {
    let CompactionCheckpoint::Summarize(request) = state_of(&task)? else {
        return Err(crate::error::Error::msg(
            "compaction summarize has another checkpoint",
        ));
    };
    let input: CompactionInput = input_of(&task)?;
    let conversation_id = runtime.conversation_id();
    let Some(model) = runtime
        .models()
        .get_model(&request.model.provider, &request.model.model_id)
    else {
        return fail_no_model(&runtime, Some(&request.model), &context).await;
    };
    // The context at `tail` is immutable, so this is the range `select` chose.
    let view = runtime
        .context(conversation_id, &context, Some(request.tail))
        .await?;
    let cut = view
        .entries
        .iter()
        .position(|entry| entry.id == request.first_kept)
        .unwrap_or(0);
    let now = runtime.now()?;
    let messages = vec![
        json!({"role": "system", "content": SUMMARIZATION_SYSTEM_PROMPT, "timestamp": now}),
        json!({
            "role": "user",
            "content": [{"type": "text", "text": summary_prompt(&summarized_messages(&view, cut), input.instructions.as_deref())}],
            "timestamp": now,
        }),
    ];
    let mut extra = request.stream_options.clone();
    extra.remove("deferred");
    extra.insert("cacheRetention".into(), json!("none"));
    let options = StreamOptions {
        extra,
        session_id: Some(ensure_provider_session_id(&runtime, &context).await?),
        reasoning: if request.thinking_level == "off" {
            None
        } else {
            Some(request.thinking_level.clone())
        },
        max_tokens: Some(request.max_tokens),
        signal: Some(runtime.signal()),
    };
    let message = runtime
        .models()
        .stream(&model, &messages, &options, &|_| {})
        .await?;
    // An abort mark or close: the abort invocation or the reopened task handles the committed state.
    if runtime.signal().is_aborted() {
        return Err(crate::error::Error::msg("Compaction was aborted"));
    }
    let summary = summary_text(&message);
    let policy = runtime.settings().retry;
    let retry = stop_reason(&message) == "error"
        && is_retryable_assistant_error(&message)
        && policy.enabled
        && request.attempt <= policy.max_retries;
    let until = if retry {
        runtime.now()?
            + retry_delay_ms(
                policy.base_delay_ms,
                policy.max_agent_delay_ms,
                request.attempt,
            )
    } else {
        0
    };
    let task_id = runtime.task_id();
    let modes = queue_modes(&runtime);
    let now = runtime.now()?;
    let runtime_for_commit = runtime.clone();
    runtime
        .commit(
            move |tx, current| async move {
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
                record_usage(&tx, conversation_id, UsageBucket::Models, &key, &usage).await?;
                if let Some(summary) = summary {
                    return Ok(Some(
                        place_summary(
                            &tx,
                            conversation_id,
                            &current,
                            request.first_kept,
                            &summary,
                            now,
                            modes,
                        )
                        .await?,
                    ));
                }
                if retry {
                    let error = message
                        .get("errorMessage")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    update_live(&tx, conversation_id, |live| {
                        if let Some(status) = compaction_status(live, task_id) {
                            status.retry = Some(RetryStatus { at: until, error });
                        }
                    })
                    .await?;
                    return Ok(Some(NextTaskState::running(
                        &CompactionCheckpoint::Retry { until, request },
                    )?));
                }
                let text = summary_failure(&message);
                update_live(&tx, conversation_id, |live| {
                    fail_compaction_status(live, task_id, &text)
                })
                .await?;
                let _ = &runtime_for_commit;
                Ok(Some(NextTaskState::Terminal {
                    outcome: TaskOutcome::Failed {
                        error: TaskOutcomeError {
                            message: text,
                            detail: Some(json!({"reason": "model_error"})),
                        },
                        result: None,
                    },
                }))
            },
            &context,
        )
        .await
}

async fn retry(task: RunningTask, runtime: TaskRuntime, context: Context) -> Result<()> {
    let CompactionCheckpoint::Retry { until, mut request } = state_of(&task)? else {
        return Err(crate::error::Error::msg(
            "compaction retry has another checkpoint",
        ));
    };
    runtime.sleep(until, &context).await?;
    request.attempt += 1;
    let attempt = request.attempt;
    let conversation_id = runtime.conversation_id();
    let task_id = runtime.task_id();
    runtime
        .commit(
            move |tx, _| async move {
                update_live(&tx, conversation_id, |live| {
                    if let Some(status) = compaction_status(live, task_id) {
                        status.attempt = attempt;
                        status.retry = None;
                    }
                })
                .await?;
                Ok(Some(NextTaskState::running(
                    &CompactionCheckpoint::Summarize(request),
                )?))
            },
            &context,
        )
        .await
}

fn queue_modes(runtime: &TaskRuntime) -> QueueModes {
    let settings = runtime.settings();
    QueueModes {
        steering_mode: settings.steering_mode,
        follow_up_mode: settings.follow_up_mode,
    }
}

/// Create a compaction task with its status in this commit. `owner` is the generation that waits for it (a blocking
/// compaction); without one it is conversation-owned, and `background` unless it is manual.
pub async fn create_compaction(
    tx: &Tx,
    conversation_id: ConversationId,
    input: &CompactionInput,
    owner: Option<TaskId>,
) -> Result<TaskId> {
    let mut options = TaskOptions::new(match owner {
        Some(owner) => TaskOwnership::Task(owner),
        None => TaskOwnership::Conversation,
    });
    options.conversation_id = Some(conversation_id);
    options.background = Some(owner.is_none() && input.reason != CompactionReason::Manual);
    let task_id = tx
        .create_task(compaction_task(), serde_json::to_value(input)?, options)
        .await?;
    let status = CompactionStatus {
        task_id,
        reason: input.reason,
        blocking: owner.is_some(),
        attempt: 1,
        retry: None,
    };
    update_live(tx, conversation_id, |live| {
        add_compaction_status(live, status)
    })
    .await?;
    Ok(task_id)
}

/// Index in `view.entries` of the first entry a summary keeps, or `None` when there is nothing to compact. Walks
/// back from the tail until `keep_recent_tokens` are kept, then cuts at the first candidate at or after that entry: an
/// entry whose contribution starts with a user or assistant message, never a tool result, and never a user entry that
/// a result of the preceding assistant's calls still follows.
pub fn select_cut(view: &ContextView, keep_recent_tokens: u64) -> Option<usize> {
    let contributions = &view.contributions;
    let start = if view.head.is_none() { 0 } else { 1 };
    let candidates: Vec<usize> = (start..contributions.len())
        .filter(|index| is_candidate(contributions, *index))
        .collect();
    let mut kept = 0u64;
    let mut cut: Option<usize> = None;
    for index in (start..contributions.len()).rev() {
        kept += contributions[index]
            .iter()
            .map(estimate_message_tokens)
            .sum::<u64>();
        if kept < keep_recent_tokens {
            continue;
        }
        cut = candidates
            .iter()
            .copied()
            .find(|candidate| *candidate >= index)
            .or_else(|| candidates.last().copied());
        break;
    }
    let cut = cut?;
    (start..cut)
        .any(|index| !contributions[index].is_empty())
        .then_some(cut)
}

fn is_candidate(contributions: &[Vec<Value>], index: usize) -> bool {
    let Some(first) = contributions[index].first() else {
        return false;
    };
    match role(first) {
        "assistant" => return true,
        "user" => {}
        _ => return false,
    }
    // A result of the preceding assistant's calls that follows this entry, before the next assistant, belongs before it.
    let mut calls: Vec<String> = Vec::new();
    for before in (0..index).rev() {
        let Some(assistant) = contributions[before]
            .iter()
            .rev()
            .find(|message| role(message) == "assistant")
        else {
            continue;
        };
        calls = super::messages::tool_calls(assistant)
            .iter()
            .map(|call| super::messages::call_id(call).to_owned())
            .collect();
        break;
    }
    if calls.is_empty() {
        return true;
    }
    for after in index..contributions.len() {
        for (position, message) in contributions[after].iter().enumerate() {
            if role(message) == "assistant" && (after > index || position > 0) {
                return true;
            }
            if role(message) == "toolResult"
                && message
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .is_some_and(|id| calls.iter().any(|call| call == id))
            {
                return false;
            }
        }
    }
    true
}

/// Model messages of the entries before `cut`: the head marker first, ordered like model context.
pub fn summarized_messages(view: &ContextView, cut: usize) -> Vec<Value> {
    let flat: Vec<Value> = view.contributions[..cut]
        .iter()
        .flatten()
        .cloned()
        .collect();
    order_tool_results(&flat)
}

/// Size of a request over `view` followed by `extra`: the usage of the newest assistant appended after the head marker,
/// whose request included the marker, plus estimates of the messages after it; without one, estimates of every
/// message.
pub fn estimate_context(view: &ContextView, extra: &[Value]) -> u64 {
    let after = view.head.as_ref().map(|head| head.id);
    let mut measured: Option<&Value> = None;
    for index in (0..view.entries.len()).rev() {
        if after.is_some_and(|after| view.entries[index].id <= after) {
            continue;
        }
        measured = view.contributions[index].iter().rev().find(|message| {
            role(message) == "assistant"
                && message
                    .get("usage")
                    .is_some_and(|usage| calculate_context_tokens(usage) > 0)
        });
        if measured.is_some() {
            break;
        }
    }
    let from = measured
        .and_then(|measured| {
            view.messages
                .iter()
                .rposition(|message| message == measured)
        })
        .map_or(0, |index| index + 1);
    let mut tokens = measured
        .and_then(|message| message.get("usage"))
        .map_or(0, calculate_context_tokens);
    for message in &view.messages[from.min(view.messages.len())..] {
        tokens += estimate_message_tokens(message);
    }
    for message in extra {
        tokens += estimate_message_tokens(message);
    }
    tokens
}

/// The summary of a clean `stop` with text and no tool call; anything else is not a summary.
fn summary_text(message: &Value) -> Option<String> {
    if stop_reason(message) != "stop" || !super::messages::tool_calls(message).is_empty() {
        return None;
    }
    let text = super::messages::content_blocks(message)
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn summary_failure(message: &Value) -> String {
    match stop_reason(message) {
        reason @ ("error" | "aborted") => {
            format!(
                "Summarization failed: {}",
                message
                    .get("errorMessage")
                    .and_then(Value::as_str)
                    .unwrap_or(reason)
            )
        }
        "length" => "Summarization hit the token limit; the summary is incomplete".to_owned(),
        _ if !super::messages::tool_calls(message).is_empty() => {
            "Summarization attempted to call a tool".to_owned()
        }
        _ => "Summarization produced no text".to_owned(),
    }
}

/// The summarizer's user message: the serialized conversation, the prompt, and any instructions.
fn summary_prompt(messages: &[Value], instructions: Option<&str>) -> String {
    let focus = instructions
        .map(|text| format!("\n\nAdditional focus: {text}"))
        .unwrap_or_default();
    format!(
        "<conversation>\n{}\n</conversation>\n\n{SUMMARIZATION_PROMPT}{focus}",
        serialize_conversation(messages)
    )
}

/// Messages as plain text, so the summarizer reads a transcript instead of continuing it. System messages are omitted.
/// Thinking is omitted too: visible text, tool calls, and tool results record what happened.
pub fn serialize_conversation(messages: &[Value]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for message in messages {
        match role(message) {
            "user" => {
                let text =
                    super::messages::content_text(message.get("content").unwrap_or(&Value::Null));
                if !text.is_empty() {
                    parts.push(format!("[User]: {text}"));
                }
            }
            "assistant" => {
                let text: Vec<&str> = super::messages::content_blocks(message)
                    .iter()
                    .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|block| block.get("text").and_then(Value::as_str))
                    .collect();
                let calls: Vec<String> = super::messages::tool_calls(message)
                    .iter()
                    .map(|call| {
                        let arguments = call
                            .get("arguments")
                            .and_then(Value::as_object)
                            .map(|object| {
                                object
                                    .iter()
                                    .map(|(key, value)| format!("{key}={value}"))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            })
                            .unwrap_or_default();
                        format!("{}({arguments})", super::messages::call_name(call))
                    })
                    .collect();
                if !text.is_empty() {
                    parts.push(format!("[Assistant]: {}", text.join("\n")));
                }
                if !calls.is_empty() {
                    parts.push(format!("[Assistant tool calls]: {}", calls.join("; ")));
                }
            }
            "toolResult" => {
                let text =
                    super::messages::content_text(message.get("content").unwrap_or(&Value::Null));
                if !text.is_empty() {
                    parts.push(format!(
                        "[Tool result]: {}",
                        truncate(&text, TOOL_RESULT_MAX_CHARS)
                    ));
                }
            }
            _ => {}
        }
    }
    parts.join("\n\n")
}

fn truncate(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let head: String = text.chars().take(max_chars).collect();
    format!(
        "{head}\n\n[... {} more characters truncated]",
        count - max_chars
    )
}

/// Place a summary supplied by a hook in its own commit.
async fn place(
    runtime: &TaskRuntime,
    first_kept: EntryId,
    summary: String,
    context: &Context,
) -> Result<()> {
    let conversation_id = runtime.conversation_id();
    let now = runtime.now()?;
    let modes = queue_modes(runtime);
    runtime
        .commit(
            move |tx, current| async move {
                Ok(Some(
                    place_summary(
                        &tx,
                        conversation_id,
                        &current,
                        first_kept,
                        &summary,
                        now,
                        modes,
                    )
                    .await?,
                ))
            },
            context,
        )
        .await
}

/// Place the summary entry and complete. A blocking compaction, owned by its generation, appends it: the generation
/// holds the run and waits. A conversation-owned one admits it as a write submission, placed at once when idle,
/// otherwise at the next boundary, or settled `stale`.
/// REMINDER: nothing else may append to a busy conversation, so every non-blocking summary goes through admission.
async fn place_summary(
    tx: &Tx,
    conversation_id: ConversationId,
    current: &TaskRecord,
    first_kept: EntryId,
    summary: &str,
    now: u64,
    modes: QueueModes,
) -> Result<NextTaskState> {
    update_live(tx, conversation_id, |live| {
        remove_compaction_status(live, current.id);
        live.compaction_failure = None;
    })
    .await?;
    let input: CompactionInput = input_of(current)?;
    let text = format!("{SUMMARY_PREFIX}{summary}{SUMMARY_SUFFIX}");
    let mut entry = EntryDraft::new(COMPACTION_ENTRY_KIND);
    entry.head = Some(DraftHead::Entry(first_kept));
    entry.model = Some(vec![
        json!({"role": "user", "content": [{"type": "text", "text": text}], "timestamp": now}),
    ]);
    entry.data = Some(json!({"reason": input.reason}));
    let result = if current.owner.is_none() {
        let draft = SubmissionDraft::Write(WriteSubmissionDraft {
            request_id: Some(format!("compaction:{}", current.id)),
            entry,
        });
        CompactionResult {
            submission_id: Some(admit_submission(tx, conversation_id, &draft, now, modes).await?),
            entry_id: None,
        }
    } else {
        CompactionResult {
            entry_id: Some(tx.append_entry(conversation_id, entry).await?.id),
            submission_id: None,
        }
    };
    NextTaskState::completed(&result)
}

/// Remove the status and complete without a summary.
async fn complete(runtime: &TaskRuntime, context: &Context) -> Result<()> {
    let conversation_id = runtime.conversation_id();
    let task_id = runtime.task_id();
    runtime
        .commit(
            move |tx, _| async move {
                update_live(&tx, conversation_id, |live| {
                    remove_compaction_status(live, task_id)
                })
                .await?;
                Ok(Some(NextTaskState::completed(&json!({}))?))
            },
            context,
        )
        .await
}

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
                update_live(&tx, conversation_id, |live| {
                    fail_compaction_status(live, task_id, &message)
                })
                .await?;
                Ok(Some(NextTaskState::Terminal {
                    outcome: TaskOutcome::Failed {
                        error: TaskOutcomeError {
                            message,
                            detail: Some(json!({"reason": "no_model"})),
                        },
                        result: None,
                    },
                }))
            },
            context,
        )
        .await
}
