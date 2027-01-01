//! The `pi.live` document: run control and presentation of the current generation and tool round. Port of
//! `harness/live.ts`.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::docs::update_doc;
use super::types::{CompactionReason, ToolDiagnostic};
use crate::documents::{define_doc, DocToken};
use crate::error::Result;
use crate::ids::{ConversationId, EntryId, SubmissionId, TaskId};
use crate::session::Tx;
use crate::types::{
    DocumentSemantics, ForkPolicy, HistoryPolicy, JsonObject, SubmissionSettlement, TaskOutcome,
    TaskRecord,
};

/// Presentation of one tool call of the current round, or of one nested call (`parent_*` set). A nested call's
/// `call_id` is `<parentCallId>/<key>`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSlot {
    /// Call id.
    pub call_id: String,
    /// Tool name.
    pub name: String,
    /// `pending`, `running` or `done`.
    pub status: String,
    /// Retained running output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Bytes the bounds dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped_bytes: Option<u64>,
    /// Lines the bounds dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped_lines: Option<u64>,
    /// Last `details()` value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    /// Diagnostics recorded through `diagnostic()`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<Vec<ToolDiagnostic>>,
    /// The tool task; absent for a call not started yet and for one the request did not offer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<TaskId>,
    /// Result entry once done (model-issued calls).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<EntryId>,
    /// Nested calls: the calling call's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_call_id: Option<String>,
    /// Nested calls: the calling task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<TaskId>,
    /// Nested calls: the arguments the call runs with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<JsonObject>,
    /// Nested calls: how the call ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<NestedToolSummary>,
}

impl ToolSlot {
    /// Whether this is a nested call's slot.
    pub fn is_nested(&self) -> bool {
        self.parent_task_id.is_some()
    }
}

/// How a nested call ended: an error flag, its execution time, its spend, and up to 500 characters of error text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NestedToolSummary {
    /// Whether it failed.
    pub is_error: bool,
    /// Execution time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Spend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    /// Error text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Presentation of one live compaction task.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionStatus {
    /// The task.
    pub task_id: TaskId,
    /// Why it runs.
    pub reason: CompactionReason,
    /// Whether a generation waits for it.
    pub blocking: bool,
    /// Summarization attempt.
    pub attempt: u32,
    /// Durable backoff before the next attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<RetryStatus>,
}

/// Durable backoff.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RetryStatus {
    /// When the next attempt starts.
    pub at: u64,
    /// The error that caused the retry.
    pub error: String,
}

/// The newest compaction that failed since a compaction last produced a summary.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionFailure {
    /// The task.
    pub task_id: TaskId,
    /// Why it ran.
    pub reason: CompactionReason,
    /// The failure.
    pub error: String,
}

/// Run control: the task that settles the run's inputs, and those inputs; present exactly while busy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunState {
    /// The task owning the run.
    pub task_id: TaskId,
    /// The run's inputs.
    pub inputs: Vec<SubmissionId>,
}

/// Presentation of the current generation attempt.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationLive {
    /// Attempt number.
    pub attempt: u32,
    /// Committed throttled partial of the in-flight response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<Value>,
    /// Durable backoff before the next attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<RetryStatus>,
    /// Provider-side deferred response being polled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred: Option<DeferredStatus>,
}

/// Presentation of a deferred provider response being polled.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeferredStatus {
    /// When the next poll runs.
    pub poll_at: u64,
}

/// Built-in live conversation state.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveState {
    /// Run control.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunState>,
    /// Current generation attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<GenerationLive>,
    /// The current tool round in call order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<ToolSlot>>,
    /// Nested calls of running tool calls, in creation order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested_tools: Option<Vec<ToolSlot>>,
    /// Live compaction tasks in task ID order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compactions: Option<Vec<CompactionStatus>>,
    /// The newest compaction failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_failure: Option<CompactionFailure>,
}

static LIVE_DOC: LazyLock<DocToken> = LazyLock::new(|| {
    define_doc(
        "pi.live",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Latest,
            fork: ForkPolicy::Initial,
        },
        JsonObject::new,
    )
    // REMINDER: a complete base whenever nothing runs: no generation and no running tool slot. Do not add a
    // delta-count bound.
    .checkpoint_when(|value, _, _| {
        let running = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_array)
                .is_some_and(|slots| {
                    slots
                        .iter()
                        .any(|slot| slot.get("status").and_then(Value::as_str) == Some("running"))
                })
        };
        value.get("generation").is_none() && !running("tools") && !running("nestedTools")
    })
    .build()
    .expect("pi.live definition is valid")
});

/// Built-in live document.
pub fn live_doc() -> &'static DocToken {
    &LIVE_DOC
}

/// Update `pi.live` of `conversation_id`.
pub async fn update_live<R>(
    tx: &Tx,
    conversation_id: ConversationId,
    change: impl FnOnce(&mut LiveState) -> R,
) -> Result<R> {
    update_doc::<LiveState, _>(tx, live_doc(), conversation_id, change).await
}

/// End the run owned by `task_id`: settle each of its inputs and remove `run`. Always removes `generation`, `tools`,
/// and `nestedTools`, whose presentation belongs to the ending run. Returns the inputs to settle with
/// `settlement` through [`settle_inputs`].
pub fn end_run(live: &mut LiveState, task_id: TaskId) -> Vec<SubmissionId> {
    let mut inputs = Vec::new();
    if live.run.as_ref().is_some_and(|run| run.task_id == task_id) {
        if let Some(run) = live.run.take() {
            inputs = run.inputs;
        }
    }
    live.generation = None;
    live.tools = None;
    live.nested_tools = None;
    inputs
}

/// Settle `inputs` with `settlement`.
pub fn settle_inputs(
    tx: &Tx,
    inputs: &[SubmissionId],
    settlement: &SubmissionSettlement,
) -> Result<()> {
    for id in inputs {
        tx.settle_submission(*id, settlement.clone())?;
    }
    Ok(())
}

/// End the run of `task_id` in `pi.live` and settle its inputs with `settlement`.
pub async fn end_run_in(
    tx: &Tx,
    conversation_id: ConversationId,
    task_id: TaskId,
    settlement: SubmissionSettlement,
) -> Result<()> {
    let inputs = update_live(tx, conversation_id, |live| end_run(live, task_id)).await?;
    settle_inputs(tx, &inputs, &settlement)
}

/// Add the status of a compaction task created in this commit; statuses stay in task ID order.
pub fn add_compaction_status(live: &mut LiveState, status: CompactionStatus) {
    live.compactions.get_or_insert_with(Vec::new).push(status);
}

/// The status of compaction task `task_id`, if listed.
pub fn compaction_status(live: &mut LiveState, task_id: TaskId) -> Option<&mut CompactionStatus> {
    live.compactions
        .as_mut()?
        .iter_mut()
        .find(|status| status.task_id == task_id)
}

/// Remove the status of compaction task `task_id`, and the list once empty.
pub fn remove_compaction_status(live: &mut LiveState, task_id: TaskId) {
    let Some(statuses) = live.compactions.as_mut() else {
        return;
    };
    if let Some(index) = statuses.iter().position(|status| status.task_id == task_id) {
        statuses.remove(index);
    }
    if statuses.is_empty() {
        live.compactions = None;
    }
}

/// Remove the status of compaction task `task_id` and record that it failed with `error`.
pub fn fail_compaction_status(live: &mut LiveState, task_id: TaskId, error: &str) {
    if let Some(status) = compaction_status(live, task_id) {
        live.compaction_failure = Some(CompactionFailure {
            task_id: status.task_id,
            reason: status.reason,
            error: error.to_owned(),
        });
    }
    remove_compaction_status(live, task_id);
}

/// The slot of tool task `task_id`, model-issued or nested, if `pi.live` still lists it.
pub fn tool_slot(live: &mut LiveState, task_id: TaskId) -> Option<&mut ToolSlot> {
    if let Some(index) = live
        .tools
        .as_ref()
        .and_then(|tools| tools.iter().position(|slot| slot.task_id == Some(task_id)))
    {
        return live.tools.as_mut().map(|tools| &mut tools[index]);
    }
    // Nested slots' task IDs ascend: each is appended in the commit that creates its task.
    let nested = live.nested_tools.as_mut()?;
    let index = nested
        .binary_search_by(|slot| slot.task_id.cmp(&Some(task_id)))
        .ok()?;
    Some(&mut nested[index])
}

/// Mark a slot done and clear its running output; the caller sets a model-issued call's result `entry`, or a nested
/// call's `summary`.
pub fn finish_slot(slot: &mut ToolSlot) {
    slot.status = "done".to_owned();
    clear_progress(slot);
}

/// Remove the nested slots below tool task `task_id`, transitively; the list holds parents before their children.
pub fn remove_nested_slots(live: &mut LiveState, task_id: TaskId) {
    let Some(nested) = live.nested_tools.as_mut() else {
        return;
    };
    let mut removed = std::collections::HashSet::new();
    removed.insert(task_id);
    for slot in nested.iter() {
        if slot
            .parent_task_id
            .is_some_and(|parent| removed.contains(&parent))
        {
            if let Some(id) = slot.task_id {
                removed.insert(id);
            }
        }
    }
    nested.retain(|slot| {
        !slot
            .parent_task_id
            .is_some_and(|parent| removed.contains(&parent))
    });
    if nested.is_empty() {
        live.nested_tools = None;
    }
}

/// Remove what a tool published while running; its result entry or a rerun replaces it.
pub fn clear_progress(slot: &mut ToolSlot) {
    slot.output = None;
    slot.dropped_bytes = None;
    slot.dropped_lines = None;
    slot.details = None;
    slot.diagnostics = None;
}

/// Harness cleanup for a terminal outcome the scheduler writes itself (`faulted` or `orphaned`). A run task ends its
/// run; a tool task's slot is marked done without an entry; a compaction task's status is removed and its failure
/// recorded. Ignores other kinds so it never creates `pi.live` elsewhere.
pub async fn settle_scheduler_outcome(
    tx: &Tx,
    record: &TaskRecord,
    outcome: &TaskOutcome,
) -> Result<()> {
    match record.kind.as_str() {
        "pi.tool" => {
            update_live(tx, record.conversation_id, |live| {
                if let Some(slot) = tool_slot(live, record.id) {
                    finish_slot(slot);
                }
                remove_nested_slots(live, record.id);
            })
            .await
        }
        "pi.compaction" => {
            let error = match outcome {
                TaskOutcome::Faulted { error } => error.message.clone(),
                TaskOutcome::Orphaned { reason } => reason.clone(),
                _ => String::new(),
            };
            update_live(tx, record.conversation_id, |live| {
                fail_compaction_status(live, record.id, &error)
            })
            .await
        }
        "pi.generation" => {
            let live_state: LiveState =
                super::docs::read_doc(tx, live_doc(), record.conversation_id).await?;
            if live_state
                .run
                .as_ref()
                .is_none_or(|run| run.task_id != record.id)
            {
                return Ok(());
            }
            super::generation::convert_partial(tx, record.conversation_id).await?;
            let settlement = match outcome {
                TaskOutcome::Faulted { error } => SubmissionSettlement::Unanswered {
                    reason: "faulted".to_owned(),
                    detail: Some(Value::String(error.message.clone())),
                },
                TaskOutcome::Orphaned { reason } => SubmissionSettlement::Unanswered {
                    reason: reason.clone(),
                    detail: None,
                },
                _ => return Ok(()),
            };
            end_run_in(tx, record.conversation_id, record.id, settlement).await
        }
        _ => Ok(()),
    }
}

/// Read `pi.live` of `conversation_id` in `tx`.
pub async fn read_live(tx: &Tx, conversation_id: ConversationId) -> Result<LiveState> {
    super::docs::read_doc(tx, live_doc(), conversation_id).await
}

/// Write `live` back as the whole `pi.live` value.
pub async fn write_live(tx: &Tx, conversation_id: ConversationId, live: &LiveState) -> Result<()> {
    let draft = tx.doc(live_doc(), conversation_id).await?;
    let next = super::docs::to_object(live)?;
    if next != draft.get()? {
        draft.replace(next)?;
    }
    Ok(())
}
