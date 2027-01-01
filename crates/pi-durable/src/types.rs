//! Durable vocabulary: records, queries, document metadata, storage writes and the `Storage` contract.
//!
//! Port of `src/types.ts` minus the harness-dependent parts (`TaskRuntime`, `TaskDefinition`,
//! `PhaseHandler`, `HookRunner`, `Task`), which reference `Agent`, `Registry`, `ExecutionEnv` and
//! `Models` and belong to the harness layer; see `docs/DURABLE_PORT.md`.
//!
//! JSON shapes are those of the TypeScript package: every record derives `Serialize`/`Deserialize`
//! so that the JSONL and SQLite backends read and write the same documents. TypeScript's generic
//! `TaskRecord<I, S, R>` becomes a monomorphic record over [`JsonValue`]; the harness converts with
//! serde at its boundary.

use std::sync::Arc;

use async_trait::async_trait;
use pi_chord::context::Context;
use pi_chord::delta::Op;
use pi_chord::json::JsonValue;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::error::{Error, Result};
pub use crate::ids::{
    ConversationId, DocumentId, EntryId, RecordId, Seq, SubmissionId, TaskId, ROOT_CONVERSATION_ID,
};
use crate::serde_util::present_value;

/// JSON object used as the root of every durable document.
pub type JsonObject = Map<String, Value>;

// ─── Document semantics ───────────────────────────────────────────────────────────────────────

/// How much history a conversation document keeps.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HistoryPolicy {
    /// Retain only current state.
    Latest,
    /// Retain history needed for as-of reads.
    Rewindable,
}

/// How a forked conversation initializes a conversation document.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ForkPolicy {
    /// At the fork cutoff (rewindable documents only).
    AsOf,
    /// From the source's current state.
    Current,
    /// From the definition's initial value.
    Initial,
}

/// Ownership and lifetime of a document; only conversation documents declare history and fork behavior.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum DocumentSemantics {
    /// One document per Session.
    Session,
    /// Owned by one conversation. `Latest` accepts `Current | Initial`; `Rewindable` accepts all three.
    Conversation {
        /// Retained history.
        history: HistoryPolicy,
        /// Fork behavior.
        fork: ForkPolicy,
    },
    /// Owned by one task; retired when the task becomes terminal.
    Task,
}

/// Where a persisted document lives.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum DocumentScope {
    /// Session scope.
    Session,
    /// Conversation scope.
    Conversation {
        /// Owning conversation.
        conversation_id: ConversationId,
    },
    /// Task scope.
    Task {
        /// Owning task.
        task_id: TaskId,
    },
}

/// Stored replay state supplied to a document's checkpoint predicate.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CheckpointInfo {
    /// Deltas already stored after the newest base, excluding the change being evaluated.
    pub deltas_since_base: usize,
}

// ─── Task vocabulary ──────────────────────────────────────────────────────────────────────────

/// Who owns a task: its conversation (a top-level task) or another task of the same conversation (a child task).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TaskOwnership {
    /// Owned by the task's conversation.
    Conversation,
    /// Owned by another task.
    Task(TaskId),
}

/// How a waiting task treats the tasks it waits on (spec section 5.5).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JoinPolicy {
    /// Fail as soon as one awaited task fails.
    FailFast,
    /// Wait for every awaited task.
    AllSettled,
}

/// Creation options for a durable task.
#[derive(Clone, Debug)]
pub struct TaskOptions {
    /// Required: a task always names its owner.
    pub ownership: TaskOwnership,
    /// Default: the owner task's conversation, or the transaction's bound conversation.
    pub conversation_id: Option<ConversationId>,
    /// Conversation-owned tasks only: excluded from ordinary idle waits, conversation aborts and cascades.
    pub background: Option<bool>,
    /// The creator awaits it only in memory; if still live when a later Harness starts, it is abort-marked `restart`.
    pub abandon_on_restart: Option<bool>,
}

impl TaskOptions {
    /// Options for a task with the given ownership and no other settings.
    pub fn new(ownership: TaskOwnership) -> Self {
        TaskOptions {
            ownership,
            conversation_id: None,
            background: None,
            abandon_on_restart: None,
        }
    }
}

/// The part of a task definition the Session needs to create a task record. The harness layer's
/// executable `Task` implements it.
pub trait TaskSpec: Send + Sync {
    /// Registered task kind persisted in `TaskRecord.kind`.
    fn name(&self) -> &str;
    /// Definition version persisted with live input and checkpoints.
    fn version(&self) -> u32;
    /// First durable checkpoint for a newly created task.
    fn initial(&self, input: &JsonValue) -> Result<JsonValue>;
}

/// Ownership selected explicitly whenever a conversation is created.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConversationOwnership {
    /// No owner.
    Ownerless,
    /// Owned by a task.
    Task(TaskId),
}

/// Fork source and inclusive parent entry through which history is inherited.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationParent {
    /// The fork source.
    pub conversation_id: ConversationId,
    /// Last inherited entry.
    pub at: EntryId,
}

/// Creator edge used for attribution, subtree abort and subtree idle waits.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationOwner {
    /// Conversation of the owning task.
    pub conversation_id: ConversationId,
    /// The owning task.
    pub task_id: TaskId,
}

/// Immutable identity, history ancestry and task ownership of a transcript scope.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationRecord {
    /// Identity.
    pub id: ConversationId,
    /// Fork ancestry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<ConversationParent>,
    /// Task ownership.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<ConversationOwner>,
}

/// An immutable override of one visible entry's contribution to model context.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextEdit {
    /// Entry whose model messages are omitted or replaced.
    pub target: EntryId,
    /// What to do with them.
    pub action: ContextEditAction,
    /// Messages contributed instead (`replace` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<Vec<Value>>,
}

/// Action of a [`ContextEdit`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ContextEditAction {
    /// Drop the target's model messages.
    Omit,
    /// Replace them.
    Replace,
}

/// Immutable transcript event with separate model-facing and application-facing payloads.
///
/// `model` holds provider messages as raw JSON (`pi-ai` `Message` values in the TypeScript package), so
/// the durable layer round-trips them losslessly and does not depend on the provider crates.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryRecord {
    /// Identity.
    pub id: EntryId,
    /// Owning conversation.
    pub conversation_id: ConversationId,
    /// Application-defined entry discriminator.
    pub kind: String,
    /// Messages contributed to model context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Vec<Value>>,
    /// JSON payload consumed by views, extensions or bookkeeping logic.
    #[serde(
        default,
        deserialize_with = "present_value::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    pub data: Option<Value>,
    /// First entry in the active context selected by this entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<EntryId>,
    /// Context-only overrides of earlier visible entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edits: Option<Vec<ContextEdit>>,
    /// Task that appended this entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_task_id: Option<TaskId>,
}

/// `head` of an [`EntryDraft`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DraftHead {
    /// Start active context at this existing entry.
    Entry(EntryId),
    /// Start active context at the newly assigned entry.
    SelfEntry,
}

/// Entry content supplied before the Session assigns identity and task attribution.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct EntryDraft {
    /// Application-defined entry discriminator.
    pub kind: String,
    /// Messages contributed to model context.
    pub model: Option<Vec<Value>>,
    /// JSON payload.
    pub data: Option<Value>,
    /// Active-context start.
    pub head: Option<DraftHead>,
    /// Context-only overrides.
    pub edits: Option<Vec<ContextEdit>>,
}

impl EntryDraft {
    /// A draft of `kind` with no payload.
    pub fn new(kind: impl Into<String>) -> Self {
        EntryDraft {
            kind: kind.into(),
            ..Default::default()
        }
    }
}

/// Status of a submission.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SubmissionStatus {
    /// Admitted, not yet in the transcript.
    Queued,
    /// Added to the transcript and owned by an active run (inputs only).
    Placed,
    /// Answered (inputs) or appended (writes).
    Done,
    /// Terminal and can no longer receive an answer.
    Unanswered,
}

/// Kind of a submission.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SubmissionKind {
    /// User input that expects an answer.
    Input,
    /// Passive entry write.
    Write,
}

/// Durable lifecycle of one admitted user input or passive entry write.
///
/// The TypeScript union is discriminated by `type` and `status`; this flat record carries the same
/// fields, with `entry`/`answer`/`reason`/`detail` present only in the states that define them.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionRecord {
    /// Identity.
    pub id: SubmissionId,
    /// Owning conversation.
    pub conversation_id: ConversationId,
    /// Host-provided deduplication key, scoped to the conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Input or write.
    #[serde(rename = "type")]
    pub kind: SubmissionKind,
    /// Lifecycle state.
    pub status: SubmissionStatus,
    /// Transcript entry (placed, done, or an unanswered input that was placed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<EntryId>,
    /// Answering entry (done inputs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<EntryId>,
    /// Why it is unanswered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Structured detail of the reason.
    #[serde(
        default,
        deserialize_with = "present_value::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    pub detail: Option<Value>,
}

/// Submission fields supplied before the Session assigns an ID.
#[derive(Clone, PartialEq, Debug)]
pub struct SubmissionCreate {
    /// Owning conversation.
    pub conversation_id: ConversationId,
    /// Deduplication key.
    pub request_id: Option<String>,
    /// Input or write.
    pub kind: SubmissionKind,
    /// Initial state (normally `Queued`).
    pub status: SubmissionStatus,
    /// Transcript entry.
    pub entry: Option<EntryId>,
    /// Answering entry.
    pub answer: Option<EntryId>,
    /// Reason of an unanswered submission.
    pub reason: Option<String>,
    /// Detail of the reason.
    pub detail: Option<Value>,
}

impl SubmissionCreate {
    /// A queued submission.
    pub fn queued(
        conversation_id: ConversationId,
        kind: SubmissionKind,
        request_id: Option<String>,
    ) -> Self {
        SubmissionCreate {
            conversation_id,
            request_id,
            kind,
            status: SubmissionStatus::Queued,
            entry: None,
            answer: None,
            reason: None,
            detail: None,
        }
    }

    /// The record this create becomes once it has an ID.
    pub fn with_id(self, id: SubmissionId) -> SubmissionRecord {
        SubmissionRecord {
            id,
            conversation_id: self.conversation_id,
            request_id: self.request_id,
            kind: self.kind,
            status: self.status,
            entry: self.entry,
            answer: self.answer,
            reason: self.reason,
            detail: self.detail,
        }
    }
}

/// Terminal status staged for a submission; identity, type and entry come from its current record.
#[derive(Clone, PartialEq, Debug)]
pub enum SubmissionSettlement {
    /// Answered by this entry.
    Done {
        /// The answering entry.
        answer: EntryId,
    },
    /// Cannot be answered.
    Unanswered {
        /// Why.
        reason: String,
        /// Structured detail.
        detail: Option<Value>,
    },
}

/// JSON-safe error snapshot persisted instead of a runtime error object.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct TaskOutcomeError {
    /// Message.
    pub message: String,
    /// Optional structured diagnostic data.
    #[serde(
        default,
        deserialize_with = "present_value::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    pub detail: Option<Value>,
}

/// Durable reason and optional result recorded when a task becomes terminal.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum TaskOutcome {
    /// The task finished.
    Completed {
        /// Its result.
        result: Value,
    },
    /// Expected task or domain failure explicitly committed by its implementation.
    Failed {
        /// The error.
        error: TaskOutcomeError,
        /// Partial result.
        #[serde(
            default,
            deserialize_with = "present_value::deserialize",
            skip_serializing_if = "Option::is_none"
        )]
        result: Option<Value>,
    },
    /// Explicit cancellation handled by the task's abort protocol.
    Aborted {
        /// Why.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// Partial result.
        #[serde(
            default,
            deserialize_with = "present_value::deserialize",
            skip_serializing_if = "Option::is_none"
        )]
        result: Option<Value>,
    },
    /// Task that cannot resume because its definition or migration is unavailable.
    Orphaned {
        /// Why.
        reason: String,
    },
    /// Runtime-detected contract failure, such as an uncaught throw or no durable progress.
    Faulted {
        /// The error.
        error: TaskOutcomeError,
    },
}

/// Scheduling status of a task state.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskStatus {
    /// Eligible for scheduling.
    Pending,
    /// Reserved by one in-memory invocation.
    Running,
    /// Parked until every awaited task is terminal.
    Waiting,
    /// Outcome decided; terminal once no ordinary owned work below is live.
    Completing,
    /// Permanently settled.
    Terminal,
}

impl TaskStatus {
    /// The persisted string.
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Pending => "pending",
            TaskStatus::Running => "running",
            TaskStatus::Waiting => "waiting",
            TaskStatus::Completing => "completing",
            TaskStatus::Terminal => "terminal",
        }
    }
}

/// Complete durable execution state of a task.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum TaskState {
    /// Eligible for scheduling.
    Pending {
        /// State from which execution resumes.
        checkpoint: Value,
    },
    /// Reserved by one in-memory task invocation.
    Running {
        /// State from which execution resumes.
        checkpoint: Value,
    },
    /// Parked until every task in `on` is terminal; then resumes at `checkpoint`.
    Waiting {
        /// State from which execution resumes.
        checkpoint: Value,
        /// Awaited tasks.
        on: Vec<TaskId>,
        /// How failures of awaited tasks are treated.
        policy: JoinPolicy,
    },
    /// Outcome decided; runs no more code.
    Completing {
        /// The decided outcome.
        outcome: TaskOutcome,
    },
    /// Permanently settled durable result receipt.
    Terminal {
        /// The outcome.
        outcome: TaskOutcome,
    },
}

impl TaskState {
    /// The scheduling status.
    pub fn status(&self) -> TaskStatus {
        match self {
            TaskState::Pending { .. } => TaskStatus::Pending,
            TaskState::Running { .. } => TaskStatus::Running,
            TaskState::Waiting { .. } => TaskStatus::Waiting,
            TaskState::Completing { .. } => TaskStatus::Completing,
            TaskState::Terminal { .. } => TaskStatus::Terminal,
        }
    }
}

/// Why an abort mark was set when not by an abort request.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskAbortReason {
    /// Abandoned after a restart (`TaskOptions::abandon_on_restart`) or below such a task.
    Restart,
}

/// Complete replacement record for one durable task state machine.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRecord {
    /// Identity.
    pub id: TaskId,
    /// Owning conversation.
    pub conversation_id: ConversationId,
    /// Registered task definition name.
    pub kind: String,
    /// Definition version used to migrate live input and checkpoints.
    pub version: u32,
    /// Original task input.
    pub input: Value,
    /// Owning task of a child task. Immutable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<TaskId>,
    /// Whether this conversation-owned task is excluded from ordinary idle waits, aborts and cascades.
    pub background: bool,
    /// Durable abort mark checked before run-mode progress is committed.
    pub abort_requested: bool,
    /// Why the mark was set when not by an abort request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abort_reason: Option<TaskAbortReason>,
    /// Set from `TaskOptions::abandon_on_restart`. Immutable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abandon_on_restart: Option<bool>,
    /// Wall-clock milliseconds of the first change to `running`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    /// Wall-clock milliseconds of the change to `terminal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    /// Execution state.
    pub state: TaskState,
    /// Small first-writer-wins values retained while the task can run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memos: Option<JsonObject>,
}

// ─── Documents ────────────────────────────────────────────────────────────────────────────────

/// Persisted lifecycle record for one create-to-retire document incarnation.
///
/// `history` and `fork` are present exactly for conversation-scoped documents.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentRecord {
    /// Unique incarnation ID; never reused when the same logical document is recreated.
    pub id: DocumentId,
    /// Stable document definition kind.
    pub kind: String,
    /// Family member key; absent for singleton documents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Scope.
    pub scope: DocumentScope,
    /// Conversation documents only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<HistoryPolicy>,
    /// Conversation documents only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<ForkPolicy>,
    /// Commit that created the incarnation, stamped by storage.
    pub created_at: Seq,
    /// Commit that retired the incarnation; absent while it is current.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_at: Option<Seq>,
}

/// Fields supplied when storage creates and stamps a new [`DocumentRecord`].
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentCreate {
    /// Incarnation ID.
    pub id: DocumentId,
    /// Definition kind.
    pub kind: String,
    /// Family member key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Scope.
    pub scope: DocumentScope,
    /// Conversation documents only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<HistoryPolicy>,
    /// Conversation documents only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<ForkPolicy>,
}

impl DocumentCreate {
    /// The record this create becomes when committed at `seq`.
    pub fn stamp(&self, seq: Seq, retired: bool) -> DocumentRecord {
        DocumentRecord {
            id: self.id,
            kind: self.kind.clone(),
            key: self.key.clone(),
            scope: self.scope,
            history: self.history,
            fork: self.fork,
            created_at: seq,
            retired_at: if retired { Some(seq) } else { None },
        }
    }

    /// The logical address of this document.
    pub fn address(&self) -> DocumentAddress {
        DocumentAddress {
            kind: self.kind.clone(),
            scope: self.scope,
            key: self.key.clone(),
        }
    }
}

impl DocumentRecord {
    /// The logical address of this document.
    pub fn address(&self) -> DocumentAddress {
        DocumentAddress {
            kind: self.kind.clone(),
            scope: self.scope,
            key: self.key.clone(),
        }
    }

    /// Whether the document keeps only its current state.
    pub fn is_current_only(&self) -> bool {
        !matches!(self.scope, DocumentScope::Conversation { .. })
            || self.history == Some(HistoryPolicy::Latest)
    }

    /// The create fields of this record (identity without commit stamps).
    pub fn to_create(&self) -> DocumentCreate {
        DocumentCreate {
            id: self.id,
            kind: self.kind.clone(),
            key: self.key.clone(),
            scope: self.scope,
            history: self.history,
            fork: self.fork,
        }
    }
}

/// One ordered scan result and its optional continuation state.
#[derive(Clone, PartialEq, Debug)]
pub struct Page<T> {
    /// The items.
    pub items: Vec<T>,
    /// Continuation, when more items remain.
    pub next: Option<Cursor>,
}

/// Backend-owned JSON continuation state that callers only round-trip to the same scan. It carries the
/// scan's order: a scan given a cursor continues in that order and rejects a different `order` in its query.
pub type Cursor = JsonObject;

/// ID order of a scan.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScanOrder {
    /// Oldest first.
    Ascending,
    /// Newest first.
    Descending,
}

impl ScanOrder {
    /// The persisted string.
    pub fn as_str(self) -> &'static str {
        match self {
            ScanOrder::Ascending => "ascending",
            ScanOrder::Descending => "descending",
        }
    }
}

/// Optional filters for an ordered conversation scan.
#[derive(Clone, Default, Debug)]
pub struct ConversationQuery {
    /// Conversations owned through this conversation.
    pub owner_conversation_id: Option<ConversationId>,
    /// Conversations owned by this task.
    pub owner_task_id: Option<TaskId>,
    /// Default ascending; with a cursor, the cursor's order.
    pub order: Option<ScanOrder>,
}

/// Inclusive ID bounds for a scan of one conversation's fork-aware history.
#[derive(Clone, Debug)]
pub struct EntryQuery {
    /// The conversation whose visible history is scanned.
    pub conversation_id: ConversationId,
    /// Oldest entry ID that may be returned.
    pub min_entry_id: Option<EntryId>,
    /// Newest entry ID that may be returned.
    pub max_entry_id: Option<EntryId>,
    /// Default descending; with a cursor, the cursor's order.
    pub order: Option<ScanOrder>,
}

impl EntryQuery {
    /// A query over the whole visible history of `conversation_id`.
    pub fn new(conversation_id: ConversationId) -> Self {
        EntryQuery {
            conversation_id,
            min_entry_id: None,
            max_entry_id: None,
            order: None,
        }
    }
}

/// Optional filters for an ordered scan of durable task records.
#[derive(Clone, Default, Debug)]
pub struct TaskQuery {
    /// Owning conversation.
    pub conversation_id: Option<ConversationId>,
    /// Task kind.
    pub kind: Option<String>,
    /// Status.
    pub status: Option<TaskStatus>,
    /// Abort mark.
    pub abort_requested: Option<bool>,
    /// Background flag.
    pub background: Option<bool>,
    /// Default ascending; with a cursor, the cursor's order.
    pub order: Option<ScanOrder>,
}

/// Optional filters for an ordered scan of submission records.
#[derive(Clone, Default, Debug)]
pub struct SubmissionQuery {
    /// Owning conversation.
    pub conversation_id: Option<ConversationId>,
    /// Status.
    pub status: Option<SubmissionStatus>,
    /// Default ascending; with a cursor, the cursor's order.
    pub order: Option<ScanOrder>,
}

/// Current state or one historical commit sequence used for document membership and content reads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DocumentPoint {
    /// The current incarnation and value.
    Current,
    /// As of this commit.
    At(Seq),
}

impl Serialize for DocumentPoint {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            DocumentPoint::Current => serializer.serialize_str("current"),
            DocumentPoint::At(seq) => serializer.serialize_u64(seq.0),
        }
    }
}

impl<'de> Deserialize<'de> for DocumentPoint {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        match Value::deserialize(deserializer)? {
            Value::String(text) if text == "current" => Ok(DocumentPoint::Current),
            Value::Number(number) if number.is_u64() => {
                Ok(DocumentPoint::At(Seq(number.as_u64().unwrap_or(0))))
            }
            other => Err(serde::de::Error::custom(format!(
                "invalid document point: {other}"
            ))),
        }
    }
}

/// Exact logical identity of a singleton or one keyed family member.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct DocumentAddress {
    /// Definition kind.
    pub kind: String,
    /// Scope.
    pub scope: DocumentScope,
    /// Absent selects the singleton; present selects one family member.
    pub key: Option<String>,
}

/// Ordered scan of document incarnations alive in one exact scope at one point.
#[derive(Clone, Debug)]
pub struct DocumentQuery {
    /// Scope.
    pub scope: DocumentScope,
    /// Point of the scan.
    pub at: DocumentPoint,
    /// Restrict to one definition kind.
    pub kind: Option<String>,
}

/// Complete checkpoint or Chord operation batch selected by the owning Session.
#[derive(Clone, PartialEq, Debug)]
pub enum DocumentContent {
    /// A complete value.
    Base {
        /// Definition version of the value shape.
        version: u32,
        /// The value.
        value: JsonObject,
    },
    /// Operations relative to the previous revision.
    Delta {
        /// Definition version of the value shape.
        version: u32,
        /// The operations.
        ops: Vec<Op>,
    },
}

impl DocumentContent {
    /// Definition version.
    pub fn version(&self) -> u32 {
        match self {
            DocumentContent::Base { version, .. } | DocumentContent::Delta { version, .. } => {
                *version
            }
        }
    }

    /// Whether this is a base.
    pub fn is_base(&self) -> bool {
        matches!(self, DocumentContent::Base { .. })
    }
}

// Hand-written so the keys come out in the TypeScript order: `{version, kind, value | ops}`.
impl Serialize for DocumentContent {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(3))?;
        match self {
            DocumentContent::Base { version, value } => {
                map.serialize_entry("version", version)?;
                map.serialize_entry("kind", "base")?;
                map.serialize_entry("value", value)?;
            }
            DocumentContent::Delta { version, ops } => {
                map.serialize_entry("version", version)?;
                map.serialize_entry("kind", "delta")?;
                map.serialize_entry("ops", &pi_chord::delta::ops_to_json(ops))?;
            }
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for DocumentContent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            version: u32,
            kind: String,
            #[serde(default)]
            value: Option<JsonObject>,
            #[serde(default)]
            ops: Option<Value>,
        }
        let raw = Raw::deserialize(deserializer)?;
        match (raw.kind.as_str(), raw.value, raw.ops) {
            ("base", Some(value), _) => Ok(DocumentContent::Base {
                version: raw.version,
                value,
            }),
            ("delta", _, Some(ops)) => Ok(DocumentContent::Delta {
                version: raw.version,
                ops: pi_chord::delta::ops_from_json(&ops).map_err(serde::de::Error::custom)?,
            }),
            _ => Err(serde::de::Error::custom("invalid document content")),
        }
    }
}

/// Exact persisted source selected for a definition-free document copy.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct DocumentCopySource {
    /// Source incarnation.
    pub id: DocumentId,
    /// Point to copy from.
    pub at: DocumentPoint,
}

/// Detached materialized value and stored definition version at a selected point.
#[derive(Clone, PartialEq, Debug)]
pub struct StoredDocument {
    /// The incarnation record.
    pub record: DocumentRecord,
    /// Stored definition version.
    pub version: u32,
    /// Materialized value.
    pub value: JsonObject,
    /// Deltas replayed after the selected base to materialize `value`.
    pub deltas_since_base: usize,
}

/// One record or document mutation in an atomic storage commit.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum StorageWrite {
    /// Create a conversation (immutable).
    #[serde(rename = "conversation")]
    Conversation {
        /// The record.
        value: ConversationRecord,
    },
    /// Create an entry (immutable).
    #[serde(rename = "entry")]
    Entry {
        /// The record.
        value: EntryRecord,
    },
    /// Create or replace a task.
    #[serde(rename = "task")]
    Task {
        /// The complete record.
        value: TaskRecord,
    },
    /// Create or replace a submission.
    #[serde(rename = "submission")]
    Submission {
        /// The complete record.
        value: SubmissionRecord,
    },
    /// Create a document incarnation with its first base.
    #[serde(rename = "document.create")]
    DocumentCreate {
        /// Identity fields.
        record: DocumentCreate,
        /// First content; always a base.
        content: DocumentContent,
    },
    /// Create a document incarnation from a persisted source.
    #[serde(rename = "document.copy")]
    DocumentCopy {
        /// Identity fields.
        record: DocumentCreate,
        /// The source to copy.
        source: DocumentCopySource,
    },
    /// Append content to a live incarnation.
    #[serde(rename = "document.change")]
    DocumentChange {
        /// The incarnation.
        id: DocumentId,
        /// Base or delta.
        content: DocumentContent,
    },
    /// Retire an incarnation.
    #[serde(rename = "document.retire")]
    DocumentRetire {
        /// The incarnation.
        id: DocumentId,
    },
}

/// Committed change of one document incarnation.
#[derive(Clone, Debug)]
pub enum DocumentCommitChange {
    /// An ordinary creation, update or retirement.
    Document {
        /// The incarnation record, stamped.
        record: DocumentRecord,
        /// Conversation owning the document; task documents derive it from their task record. `None` only for Session documents.
        conversation_id: Option<ConversationId>,
        /// Definition version of `value`; absent when this commit retired the incarnation.
        version: Option<u32>,
        /// Exact adopted immutable revision (always a JSON object), or `None` when this commit retired the incarnation.
        value: Option<Arc<Value>>,
        /// Exact adopted operations for an ordinary update; empty for creation and retirement.
        ops: Vec<Op>,
    },
    /// Definition-free child initialization; consumers hydrate through state or watch acquisition.
    Copy {
        /// The new incarnation record.
        record: DocumentRecord,
        /// Owning conversation.
        conversation_id: ConversationId,
        /// Copy source.
        source: DocumentCopySource,
    },
}

/// One change of a [`CommitPublication`].
#[derive(Clone, Debug)]
pub enum CommitChange {
    /// A conversation was created.
    Conversation(ConversationRecord),
    /// An entry was appended.
    Entry(EntryRecord),
    /// A task record was written.
    Task(TaskRecord),
    /// A submission record was written.
    Submission(SubmissionRecord),
    /// A document changed.
    Document(DocumentCommitChange),
}

/// Every immutable change from one successful Session commit. Change order is unspecified.
#[derive(Clone, Debug)]
pub struct CommitPublication {
    /// The commit sequence.
    pub seq: Seq,
    /// The changes.
    pub changes: Vec<CommitChange>,
}

/// Why a Session ended.
#[derive(Clone, Debug)]
pub enum SessionEnd {
    /// `close()`.
    Closed,
    /// A failed Storage call, whose error it carries.
    Failed(Error),
}

/// Terminal result of one document watch.
#[derive(Clone, Debug)]
pub enum WatchEnd {
    /// `stop()` was called.
    Stopped,
    /// The caller's context was cancelled.
    Cancelled,
    /// The Session closed.
    SessionClosed,
    /// The incarnation was retired.
    Retired,
    /// The listener returned an error.
    ListenerError(Error),
    /// The Session failed; carries what failed it, usually a storage error.
    SessionFailed(Error),
}

/// An entry with the sequence of the commit that persisted it.
#[derive(Clone, PartialEq, Debug)]
pub struct StoredEntry {
    /// The entry.
    pub entry: EntryRecord,
    /// The commit that persisted it.
    pub commit_seq: Seq,
}

/// Atomic persistence boundary for Session records.
///
/// Storage trusts the owning Session to supply semantically valid records, references, ancestry and
/// transitions. Implementations enforce atomicity, global ID ownership, immutable conversation/entry
/// creation, document record consistency and detached values; Session serializes commits.
///
/// An error a method returns is final: it fails the Session, which nothing retries, so retry transient
/// failures inside the method. Two errors of a read fail only that read: [`Error::StorageRequest`]
/// (an invalid request, with no durable effect) and a rejection because the caller's context was
/// aborted. Any error from `commit()` or `mint_id()` is fatal.
///
/// Concurrency: implementations are `Send + Sync` and used through `Arc<dyn Storage>`; every method
/// takes `&self` and may be called concurrently, but the Session never overlaps two `commit()` calls.
#[async_trait]
pub trait Storage: Send + Sync {
    /// Atomically persist one batch and return its sequence. Once resolved, later reads observe it.
    async fn commit(&self, writes: &[StorageWrite], context: &Context) -> Result<Seq>;

    /// A fresh candidate from the Session-global numeric ID namespace, greater than every ID minted or
    /// stored before, also across reopen: scans order by ID as creation order, and the Harness relies on it.
    /// (`mintId<I>()` in TypeScript; wrap the result with `I::from`, or use [`mint`].)
    async fn mint_id(&self) -> Result<u64>;

    /// Look up one conversation by exact ID.
    async fn conversation(
        &self,
        id: ConversationId,
        context: &Context,
    ) -> Result<Option<ConversationRecord>>;

    /// Scan conversations in `query.order` (default ascending) by ID.
    async fn scan_conversations(
        &self,
        query: &ConversationQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<ConversationRecord>>;

    /// Look up one global entry and the sequence of the commit that persisted it.
    async fn entry(&self, id: EntryId, context: &Context) -> Result<Option<StoredEntry>>;

    /// Look up one entry only when it is visible through the requested conversation's ancestry.
    async fn visible_entry(
        &self,
        conversation_id: ConversationId,
        id: EntryId,
        context: &Context,
    ) -> Result<Option<StoredEntry>>;

    /// The newest visible entry with a `head` at or below the optional inclusive cutoff. The returned
    /// entry is the marker; its `head` value is the range's actual lower bound.
    async fn find_latest_head_marker(
        &self,
        conversation_id: ConversationId,
        at_or_before_entry_id: Option<EntryId>,
        context: &Context,
    ) -> Result<Option<EntryRecord>>;

    /// Scan the inclusive visible range in `query.order` (default descending), returning at most `limit` entries.
    async fn scan_entries(
        &self,
        query: &EntryQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<EntryRecord>>;

    /// Look up the latest complete record for one task.
    async fn task(&self, id: TaskId, context: &Context) -> Result<Option<TaskRecord>>;

    /// Scan task records matching every supplied filter in `query.order` (default ascending) by ID.
    async fn scan_tasks(
        &self,
        query: &TaskQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<TaskRecord>>;

    /// Look up the latest complete record for one admitted submission.
    async fn submission(
        &self,
        id: SubmissionId,
        context: &Context,
    ) -> Result<Option<SubmissionRecord>>;

    /// Scan submissions matching every supplied filter in `query.order` (default ascending) by ID.
    async fn scan_submissions(
        &self,
        query: &SubmissionQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<SubmissionRecord>>;

    /// Find a submission by its conversation-scoped host deduplication key.
    async fn submission_by_request(
        &self,
        conversation_id: ConversationId,
        request_id: &str,
        context: &Context,
    ) -> Result<Option<SubmissionRecord>>;

    /// Resolve the incarnation occupying one exact logical address at the selected point.
    async fn find_document(
        &self,
        address: &DocumentAddress,
        at: DocumentPoint,
        context: &Context,
    ) -> Result<Option<DocumentRecord>>;

    /// Materialize one specific incarnation by ID at the selected point without following a replacement at its address.
    async fn document(
        &self,
        id: DocumentId,
        at: DocumentPoint,
        context: &Context,
    ) -> Result<Option<StoredDocument>>;

    /// Scan incarnations alive in one exact scope at the selected point.
    async fn scan_documents(
        &self,
        query: &DocumentQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<DocumentRecord>>;

    /// Release backend resources; all later operations must reject.
    async fn close(&self, context: &Context) -> Result<()>;
}

/// `Storage::mint_id` as a typed ID (`storage.mintId<I>()`).
pub async fn mint<I: RecordId>(storage: &dyn Storage) -> Result<I> {
    Ok(I::from(storage.mint_id().await?))
}
