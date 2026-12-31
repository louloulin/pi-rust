//! Transaction of one Session commit callback. Port of `src/session/transaction.ts`.
//!
//! Every asynchronous operation is tracked so callback settlement can reject and drain unfinished work.
//! The Session calls one settlement method, then either discards prepared changes or adopts them once after
//! Storage succeeds.
//!
//! [`Tx`] is a cheap, cloneable handle (an `Arc`), so commit callbacks are ordinary `async move` closures:
//!
//! ```ignore
//! session.commit(|tx| async move { tx.append_entry(root, EntryDraft::new("note")).await.map(|e| e.id) }, &ctx).await?;
//! ```

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use pi_chord::context::Context;
use pi_chord::json::JsonValue;
use serde_json::Value;
use tokio::sync::{Notify, OnceCell};

use super::forks::prepare_fork_document_copies;
use super::ordered::OrderedMap;
use super::session::{LoadedDocument, SessionInner};
use super::tracker::{Change, DocDraft, Prepared, TrackedDoc};
use crate::documents::{
    address_id, check_record_scope, check_record_version, check_stored_record_scope,
    document_create, materialize_document_value, resolve_address, DocDefinition, DocOwner,
    DocToken, ResolvedAddress,
};
use crate::entries::Entry;
use crate::error::{Error, Result};
use crate::ids::{ConversationId, DocumentId, EntryId, Seq, SubmissionId, TaskId};
use crate::types::{
    mint, ConversationOwner, ConversationOwnership, ConversationParent, ConversationQuery,
    ConversationRecord, Cursor, DocumentCommitChange, DocumentContent, DocumentCopySource,
    DocumentCreate, DocumentQuery, DocumentRecord, DocumentScope, EntryDraft, EntryQuery,
    EntryRecord, Page, StorageWrite, SubmissionCreate, SubmissionKind, SubmissionRecord,
    SubmissionSettlement, SubmissionStatus, TaskOptions, TaskOwnership, TaskQuery, TaskRecord,
    TaskSpec, TaskState, TaskStatus, ROOT_CONVERSATION_ID,
};

const INTERNAL_SCAN_PAGE_SIZE: usize = 256;

/// A staged submission change: a settlement, or the placement of a queued submission at its entry.
#[derive(Clone, Debug)]
enum SubmissionChange {
    Settle(SubmissionSettlement),
    Place(EntryId),
}

/// Complete record after applying one change, or `None` when the record stays as it is. Placement turns a
/// queued input `placed` and a queued write `done`; only a placed input can be answered. A settled record stays.
fn apply_submission_change(
    current: &SubmissionRecord,
    change: &SubmissionChange,
) -> Result<Option<SubmissionRecord>> {
    if matches!(
        current.status,
        SubmissionStatus::Done | SubmissionStatus::Unanswered
    ) {
        return Ok(None);
    }
    let mut next = current.clone();
    match change {
        SubmissionChange::Place(entry) => {
            if current.status != SubmissionStatus::Queued {
                return Err(Error::msg(format!(
                    "Submission {} is not queued",
                    current.id
                )));
            }
            next.status = if current.kind == SubmissionKind::Input {
                SubmissionStatus::Placed
            } else {
                SubmissionStatus::Done
            };
            next.entry = Some(*entry);
        }
        SubmissionChange::Settle(SubmissionSettlement::Done { answer }) => {
            if current.status != SubmissionStatus::Placed {
                return Err(Error::msg(format!(
                    "Submission {} is not a placed input",
                    current.id
                )));
            }
            next.status = SubmissionStatus::Done;
            next.answer = Some(*answer);
        }
        SubmissionChange::Settle(SubmissionSettlement::Unanswered { reason, detail }) => {
            next.status = SubmissionStatus::Unanswered;
            next.reason = Some(reason.clone());
            next.detail = detail.clone();
        }
    }
    Ok(Some(next))
}

/// Defaults a commit binds to: `tx.create_task()` conversation and the task attributed to appended entries.
#[derive(Clone, Copy, Default, Debug)]
pub struct TransactionScope {
    /// Default conversation of `create_task`.
    pub conversation_id: Option<ConversationId>,
    /// Task whose runtime commit this is; stamped as `by_task_id` on appended entries.
    pub task_id: Option<TaskId>,
}

/// Committed and candidate state for one task touched by this transaction.
#[derive(Default)]
struct TransactionTask {
    committed: Option<Option<TaskRecord>>,
    write: Option<TaskWrite>,
    publication_conversation_id: Option<ConversationId>,
}

struct TaskWrite {
    create: bool,
    record: TaskRecord,
}

/// Storage/cache provenance of one staged document incarnation.
enum DocumentTarget {
    Loaded(Arc<LoadedDocument>),
    Created {
        record: DocumentCreate,
        version: u32,
        tracker: Arc<TrackedDoc>,
    },
    ForkCopy {
        record: DocumentCreate,
        source: DocumentCopySource,
    },
    RetireOnly(DocumentRecord),
}

/// One document incarnation acquired, created or retired by this transaction.
struct DocEntry {
    address_id: String,
    address: crate::types::DocumentAddress,
    /// Memoized public acquisition; unset for metadata-only retirement.
    draft: OnceCell<DocDraft>,
    state: Mutex<DocEntryState>,
}

struct DocEntryState {
    /// Absent for definition-free fork copies and retirement entries discovered by a terminal-task scan.
    definition: Option<Arc<DocDefinition>>,
    target: Option<DocumentTarget>,
    change: Option<Change>,
    prepared: Option<Prepared>,
    retire_on_commit: bool,
    /// Whether a public acquisition (`doc()`) exists or is in flight for this entry (JS `draftPromise`).
    has_draft: bool,
}

/// A record that is either already committed or about to be created.
#[derive(Clone)]
enum PlanRecord {
    Committed(DocumentRecord),
    New(DocumentCreate),
}

impl PlanRecord {
    fn id(&self) -> DocumentId {
        match self {
            PlanRecord::Committed(record) => record.id,
            PlanRecord::New(record) => record.id,
        }
    }

    fn scope(&self) -> DocumentScope {
        match self {
            PlanRecord::Committed(record) => record.scope,
            PlanRecord::New(record) => record.scope,
        }
    }

    fn fork(&self) -> Option<crate::types::ForkPolicy> {
        match self {
            PlanRecord::Committed(record) => record.fork,
            PlanRecord::New(record) => record.fork,
        }
    }
}

struct PlanChange {
    tracker: Arc<TrackedDoc>,
    prepared: Option<Prepared>,
    /// The prepared value and operations, kept after `prepared` is consumed by adoption.
    value: Arc<Value>,
    ops: Vec<pi_chord::delta::Op>,
    version: u32,
    /// The cached incarnation this change updates; absent when it creates one.
    loaded: Option<Arc<LoadedDocument>>,
    definition: Option<Arc<DocDefinition>>,
}

/// What one staged incarnation writes and publishes, decided once before Storage admission so adoption
/// only applies it.
struct DocumentPlan {
    address_id: String,
    record: PlanRecord,
    retire: bool,
    /// Creation, copy or change content; absent when only retirement is written.
    content: Option<StorageWrite>,
    change: Option<PlanChange>,
    /// Resolved before Storage admission so adoption performs no reads.
    conversation_id: Option<ConversationId>,
}

struct TxState {
    sealed: bool,
    has_table_write: bool,
    /// Atomic batch; conversation and entry writes stage eagerly, while task and document writes assemble later.
    writes: Vec<StorageWrite>,
    created_conversation_ids: HashSet<ConversationId>,
    fork_source_conversation_ids: HashSet<ConversationId>,
    fork_source_document_ids: HashSet<DocumentId>,
    tasks_by_id: OrderedMap<TaskId, TransactionTask>,
    submissions: OrderedMap<SubmissionId, SubmissionRecord>,
    submission_changes: Vec<(SubmissionId, SubmissionChange)>,
    plans: Vec<DocumentPlan>,
    documents: Vec<Arc<DocEntry>>,
    latest_document_by_address: HashMap<String, Arc<DocEntry>>,
}

struct TxInner {
    host: Arc<SessionInner>,
    context: Context,
    scope: TransactionScope,
    state: Mutex<TxState>,
    pending: AtomicUsize,
    drained: Notify,
}

/// Transaction surface of one Session commit callback. Cloneable handle; all clones are the same transaction.
///
/// Table reads must precede the first table write ([`Error::ReadAfterWrite`]). Inside the callback read
/// only through the transaction: Session reads (`snapshot`, `document_state`, `watch_doc`) queue behind the
/// mutation line the callback holds and then never resolve.
#[derive(Clone)]
pub struct Tx {
    inner: Arc<TxInner>,
}

/// Counts one in-flight operation; the transaction waits for every one before it settles.
struct OpGuard(Arc<TxInner>);

impl Drop for OpGuard {
    fn drop(&mut self) {
        if self.0.pending.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.drained.notify_waiters();
        }
    }
}

impl Tx {
    pub(crate) fn new(host: Arc<SessionInner>, context: Context, scope: TransactionScope) -> Tx {
        Tx {
            inner: Arc::new(TxInner {
                host,
                context,
                scope,
                state: Mutex::new(TxState {
                    sealed: false,
                    has_table_write: false,
                    writes: Vec::new(),
                    created_conversation_ids: HashSet::new(),
                    fork_source_conversation_ids: HashSet::new(),
                    fork_source_document_ids: HashSet::new(),
                    tasks_by_id: OrderedMap::new(),
                    submissions: OrderedMap::new(),
                    submission_changes: Vec::new(),
                    plans: Vec::new(),
                    documents: Vec::new(),
                    latest_document_by_address: HashMap::new(),
                }),
                pending: AtomicUsize::new(0),
                drained: Notify::new(),
            }),
        }
    }

    fn storage(&self) -> &dyn crate::types::Storage {
        self.inner.host.storage()
    }

    fn context(&self) -> &Context {
        &self.inner.context
    }

    fn assert_open(&self) -> Result<()> {
        if self.inner.state.lock().sealed {
            Err(Error::msg("Transaction has settled"))
        } else {
            Ok(())
        }
    }

    fn track(&self) -> OpGuard {
        self.inner.pending.fetch_add(1, Ordering::AcqRel);
        OpGuard(self.inner.clone())
    }

    /// A table read: rejected after the first table write, and tracked for settlement.
    async fn read<T>(&self, method: &str, read: impl Future<Output = Result<T>>) -> Result<T> {
        {
            let state = self.inner.state.lock();
            if state.sealed {
                return Err(Error::msg("Transaction has settled"));
            }
            if state.has_table_write {
                return Err(Error::ReadAfterWrite(method.to_owned()));
            }
        }
        let _op = self.track();
        read.await
    }

    /// A table write: marks the first write and is tracked for settlement.
    async fn write<T>(&self, write: impl Future<Output = Result<T>>) -> Result<T> {
        {
            let mut state = self.inner.state.lock();
            if state.sealed {
                return Err(Error::msg("Transaction has settled"));
            }
            state.has_table_write = true;
        }
        let _op = self.track();
        write.await
    }

    // ─── Table reads ──────────────────────────────────────────────────────────────────────────

    /// Committed conversation.
    pub async fn conversation(&self, id: ConversationId) -> Result<Option<ConversationRecord>> {
        self.read(
            "conversation",
            self.storage().conversation(id, self.context()),
        )
        .await
    }

    /// Committed entry (global lookup, not visibility checked).
    pub async fn entry(&self, id: EntryId) -> Result<Option<EntryRecord>> {
        self.read("entry", async {
            Ok(self
                .storage()
                .entry(id, self.context())
                .await?
                .map(|stored| stored.entry))
        })
        .await
    }

    /// Committed entry of the typed `kind`; `None` when the entry is absent or has another kind.
    pub async fn entry_of(&self, kind: &Entry, id: EntryId) -> Result<Option<EntryRecord>> {
        Ok(self
            .entry(id)
            .await?
            .filter(|entry| entry.kind == kind.kind()))
    }

    /// Committed task record.
    pub async fn task(&self, id: TaskId) -> Result<Option<TaskRecord>> {
        self.read("task", self.committed_task(id)).await
    }

    /// Scan conversations.
    pub async fn scan_conversations(
        &self,
        query: &ConversationQuery,
        limit: usize,
        cursor: Option<&Cursor>,
    ) -> Result<Page<ConversationRecord>> {
        self.read(
            "scanConversations",
            self.storage()
                .scan_conversations(query, limit, cursor, self.context()),
        )
        .await
    }

    /// Scan visible entries.
    pub async fn scan_entries(
        &self,
        query: &EntryQuery,
        limit: usize,
        cursor: Option<&Cursor>,
    ) -> Result<Page<EntryRecord>> {
        self.read(
            "scanEntries",
            self.storage()
                .scan_entries(query, limit, cursor, self.context()),
        )
        .await
    }

    /// Newest visible entry of the conversation that carries a `head`.
    pub async fn latest_head_marker(
        &self,
        conversation_id: ConversationId,
    ) -> Result<Option<EntryRecord>> {
        self.read(
            "latestHeadMarker",
            self.storage()
                .find_latest_head_marker(conversation_id, None, self.context()),
        )
        .await
    }

    /// Scan tasks.
    pub async fn scan_tasks(
        &self,
        query: &TaskQuery,
        limit: usize,
        cursor: Option<&Cursor>,
    ) -> Result<Page<TaskRecord>> {
        self.read(
            "scanTasks",
            self.storage()
                .scan_tasks(query, limit, cursor, self.context()),
        )
        .await
    }

    /// Committed submission record (internal).
    pub async fn submission(&self, id: SubmissionId) -> Result<Option<SubmissionRecord>> {
        self.read("submission", self.storage().submission(id, self.context()))
            .await
    }

    /// Committed submission with a conversation-scoped request ID.
    pub async fn submission_by_request(
        &self,
        conversation_id: ConversationId,
        request_id: &str,
    ) -> Result<Option<SubmissionRecord>> {
        self.read(
            "submissionByRequest",
            self.storage()
                .submission_by_request(conversation_id, request_id, self.context()),
        )
        .await
    }

    // ─── Table writes ─────────────────────────────────────────────────────────────────────────

    /// Create a conversation with explicitly selected ownership.
    pub async fn create_conversation(
        &self,
        ownership: ConversationOwnership,
    ) -> Result<ConversationRecord> {
        self.write(self.stage_conversation(None, ownership, None))
            .await
    }

    /// Internal final-form bootstrap path for the reserved root identity.
    pub async fn create_root_conversation(&self) -> Result<ConversationRecord> {
        self.write(self.stage_conversation(
            None,
            ConversationOwnership::Ownerless,
            Some(ROOT_CONVERSATION_ID),
        ))
        .await
    }

    /// Create a history fork at one concrete visible entry with explicitly selected ownership.
    pub async fn fork_conversation(
        &self,
        parent_conversation_id: ConversationId,
        at: EntryId,
        ownership: ConversationOwnership,
    ) -> Result<ConversationRecord> {
        self.write(self.stage_conversation(
            Some(ConversationParent {
                conversation_id: parent_conversation_id,
                at,
            }),
            ownership,
            None,
        ))
        .await
    }

    async fn stage_conversation(
        &self,
        parent: Option<ConversationParent>,
        ownership: ConversationOwnership,
        reserved_id: Option<ConversationId>,
    ) -> Result<ConversationRecord> {
        let owner_task_id = match ownership {
            ConversationOwnership::Task(task_id) => Some(task_id),
            ConversationOwnership::Ownerless => None,
        };
        let id = match reserved_id {
            Some(id) => id,
            None => mint::<ConversationId>(self.storage()).await?,
        };
        self.assert_open()?;
        let mut owner = None;
        if let Some(task_id) = owner_task_id {
            let task = self.current_task(task_id).await?;
            self.assert_open()?;
            let Some(task) = task else {
                return Err(Error::msg(format!(
                    "Conversation owner task {task_id} does not exist"
                )));
            };
            owner = Some(ConversationOwner {
                conversation_id: task.conversation_id,
                task_id,
            });
        }
        let record = ConversationRecord { id, parent, owner };
        let copies = match parent {
            None => Vec::new(),
            Some(parent) => {
                prepare_fork_document_copies(
                    self.storage(),
                    parent.conversation_id,
                    parent.at,
                    id,
                    self.context(),
                )
                .await?
            }
        };
        self.assert_open()?;
        {
            let mut state = self.inner.state.lock();
            for copy in copies {
                state.fork_source_document_ids.insert(copy.source.id);
                let entry = Arc::new(DocEntry {
                    address_id: address_id(&copy.record.address()),
                    address: copy.record.address(),
                    draft: OnceCell::new(),
                    state: Mutex::new(DocEntryState {
                        definition: None,
                        target: Some(DocumentTarget::ForkCopy {
                            record: copy.record,
                            source: copy.source,
                        }),
                        change: None,
                        prepared: None,
                        retire_on_commit: false,
                        has_draft: false,
                    }),
                });
                state.documents.push(entry.clone());
                state
                    .latest_document_by_address
                    .insert(entry.address_id.clone(), entry);
            }
            if let Some(parent) = parent {
                state
                    .fork_source_conversation_ids
                    .insert(parent.conversation_id);
            }
            state.created_conversation_ids.insert(id);
            state.writes.push(StorageWrite::Conversation {
                value: record.clone(),
            });
        }
        self.inner.host.conversation_created(self, &record).await?;
        self.assert_open()?;
        Ok(record)
    }

    /// Append an entry. The returned record is Session-owned and immutable; it may be shared with commit
    /// listeners. Use [`Entry::draft`] to build a draft of a typed kind.
    pub async fn append_entry(
        &self,
        conversation_id: ConversationId,
        draft: EntryDraft,
    ) -> Result<EntryRecord> {
        self.write(async {
            self.require_conversation(conversation_id).await?;
            self.assert_open()?;
            let id = mint::<EntryId>(self.storage()).await?;
            self.assert_open()?;
            let record = EntryRecord {
                id,
                conversation_id,
                kind: draft.kind,
                model: draft.model,
                data: draft.data,
                head: draft.head.map(|head| match head {
                    crate::types::DraftHead::SelfEntry => id,
                    crate::types::DraftHead::Entry(entry) => entry,
                }),
                edits: draft.edits,
                by_task_id: self.inner.scope.task_id,
            };
            self.inner.state.lock().writes.push(StorageWrite::Entry {
                value: record.clone(),
            });
            Ok(record)
        })
        .await
    }

    /// Create a task record; the owner is validated again against its final candidate during assembly.
    pub async fn create_task(
        &self,
        task: &dyn TaskSpec,
        input: JsonValue,
        options: TaskOptions,
    ) -> Result<TaskId> {
        self.write(async {
            let mut owner: Option<TaskRecord> = None;
            if let TaskOwnership::Task(owner_id) = options.ownership {
                owner = self.current_task(owner_id).await?;
                self.assert_open()?;
                let Some(found) = &owner else {
                    return Err(Error::msg(format!("Task owner {owner_id} does not exist")));
                };
                if options.background == Some(true) {
                    return Err(Error::type_error("A child task cannot be background"));
                }
                if options
                    .conversation_id
                    .is_some_and(|id| id != found.conversation_id)
                {
                    return Err(Error::msg(format!(
                        "A child task lives in its owner's conversation {}",
                        found.conversation_id
                    )));
                }
            }
            let conversation_id = owner
                .as_ref()
                .map(|owner| owner.conversation_id)
                .or(options.conversation_id)
                .or(self.inner.scope.conversation_id)
                .ok_or_else(|| {
                    Error::type_error("Tx.createTask() requires options.conversationId")
                })?;
            self.require_conversation(conversation_id).await?;
            self.assert_open()?;
            let checkpoint = task.initial(&input)?;
            let id = mint::<TaskId>(self.storage()).await?;
            self.assert_open()?;
            let record = TaskRecord {
                id,
                conversation_id,
                kind: task.name().to_owned(),
                version: task.version(),
                input,
                owner: owner.as_ref().map(|owner| owner.id),
                background: options.background.unwrap_or(false),
                abort_requested: false,
                abort_reason: None,
                abandon_on_restart: if options.abandon_on_restart == Some(true) {
                    Some(true)
                } else {
                    None
                },
                started_at: None,
                ended_at: None,
                state: TaskState::Pending { checkpoint },
                memos: None,
            };
            self.inner.state.lock().tasks_by_id.insert(
                id,
                TransactionTask {
                    write: Some(TaskWrite {
                        create: true,
                        record,
                    }),
                    ..Default::default()
                },
            );
            Ok(id)
        })
        .await
    }

    /// Create a raw submission record with a fresh ID. No admission rules apply: no busy check, no inbox
    /// queueing, no placement.
    pub async fn create_submission(&self, create: SubmissionCreate) -> Result<SubmissionRecord> {
        self.write(async {
            self.require_conversation(create.conversation_id).await?;
            self.assert_open()?;
            let id = mint::<SubmissionId>(self.storage()).await?;
            self.assert_open()?;
            let record = create.with_id(id);
            self.inner
                .state
                .lock()
                .submissions
                .insert(id, record.clone());
            Ok(record)
        })
        .await
    }

    /// Settle a queued or placed submission; only a placed input can be answered, and a settled submission
    /// stays unchanged. Resolved during assembly against this transaction's latest record of the submission,
    /// so it is not a caller table read and works after the first table write.
    pub fn settle_submission(
        &self,
        id: SubmissionId,
        settlement: SubmissionSettlement,
    ) -> Result<()> {
        let mut state = self.inner.state.lock();
        if state.sealed {
            return Err(Error::msg("Transaction has settled"));
        }
        state.has_table_write = true;
        state
            .submission_changes
            .push((id, SubmissionChange::Settle(settlement)));
        Ok(())
    }

    /// Place a queued submission at `entry`: an input becomes `placed`, a write `done`.
    pub fn place_submission(&self, id: SubmissionId, entry: EntryId) -> Result<()> {
        let mut state = self.inner.state.lock();
        if state.sealed {
            return Err(Error::msg("Transaction has settled"));
        }
        state.has_table_write = true;
        state
            .submission_changes
            .push((id, SubmissionChange::Place(entry)));
        Ok(())
    }

    /// Internal: replace one task record completely. Tasks change their own state through their runtime.
    pub fn set_task(&self, value: TaskRecord) -> Result<()> {
        let mut state = self.inner.state.lock();
        if state.sealed {
            return Err(Error::msg("Transaction has settled"));
        }
        state.has_table_write = true;
        let id = value.id;
        let task = state
            .tasks_by_id
            .get_or_insert_with(id, TransactionTask::default);
        let candidate = task.write.as_ref().map(|write| &write.record);
        if candidate.is_some_and(|candidate| candidate.state.status() == TaskStatus::Terminal) {
            return Err(Error::msg(format!(
                "Task {id} already has a terminal candidate"
            )));
        }
        if candidate.is_some_and(|candidate| candidate.conversation_id != value.conversation_id) {
            return Err(Error::msg(format!("Task {id} cannot change conversations")));
        }
        let stamped = self.stamp_times(value, candidate);
        let create = task.write.as_ref().is_some_and(|write| write.create);
        task.write = Some(TaskWrite {
            create,
            record: stamped,
        });
        Ok(())
    }

    /// Internal: candidate records of the tasks this transaction created or replaced so far.
    pub fn staged_tasks(&self) -> Vec<TaskRecord> {
        let state = self.inner.state.lock();
        state
            .tasks_by_id
            .values()
            .filter_map(|task| task.write.as_ref().map(|write| write.record.clone()))
            .collect()
    }

    /// Internal: conversations this transaction created or forked so far.
    pub fn staged_conversations(&self) -> Vec<ConversationRecord> {
        let state = self.inner.state.lock();
        state
            .writes
            .iter()
            .filter_map(|write| match write {
                StorageWrite::Conversation { value } => Some(value.clone()),
                _ => None,
            })
            .collect()
    }

    // ─── Documents ────────────────────────────────────────────────────────────────────────────

    /// The draft of a singleton document, created with its initial value when absent. Changes are stored on
    /// commit. `owner` selects the scope's owner (`DocOwner::Session` for session documents).
    pub async fn doc(&self, token: &DocToken, owner: impl Into<DocOwner>) -> Result<DocDraft> {
        self.doc_inner(token, owner.into(), None, None).await
    }

    /// The draft of one member of a document family; `initial(seed)` runs only when the member is absent.
    pub async fn doc_family(
        &self,
        token: &DocToken,
        owner: impl Into<DocOwner>,
        key: &str,
        seed: JsonValue,
    ) -> Result<DocDraft> {
        self.doc_inner(token, owner.into(), Some(key), Some(seed))
            .await
    }

    async fn doc_inner(
        &self,
        token: &DocToken,
        owner: DocOwner,
        key: Option<&str>,
        seed: Option<JsonValue>,
    ) -> Result<DocDraft> {
        self.assert_open()?;
        let definition = token.definition.clone();
        let resolved = resolve_address(&definition, owner, key)?;
        self.assert_task_documents_open(&resolved)?;
        let (entry, skip_load) = {
            let mut state = self.inner.state.lock();
            let latest = state.latest_document_by_address.get(&resolved.id).cloned();
            match latest {
                Some(latest) if !latest.state.lock().retire_on_commit => (latest, false),
                other => {
                    let skip_load = other.is_some();
                    let entry = Arc::new(DocEntry {
                        address_id: resolved.id.clone(),
                        address: resolved.address.clone(),
                        draft: OnceCell::new(),
                        state: Mutex::new(DocEntryState {
                            definition: Some(definition.clone()),
                            target: None,
                            change: None,
                            prepared: None,
                            retire_on_commit: false,
                            has_draft: true,
                        }),
                    });
                    state.documents.push(entry.clone());
                    state
                        .latest_document_by_address
                        .insert(entry.address_id.clone(), entry.clone());
                    (entry, skip_load)
                }
            }
        };
        entry.state.lock().has_draft = true;
        let _op = self.track();
        let draft = entry
            .draft
            .get_or_try_init(|| async {
                let is_fork_copy = matches!(
                    entry.state.lock().target,
                    Some(DocumentTarget::ForkCopy { .. })
                );
                if is_fork_copy {
                    self.acquire_fork_copy(&entry, &definition).await
                } else {
                    self.acquire(&entry, &definition, seed.as_ref(), skip_load)
                        .await
                }
            })
            .await?;
        Ok(draft.clone())
    }

    /// Retire a singleton document. A draft acquired earlier in this transaction persists its final content
    /// before retirement; a later `doc()` in the same transaction creates a replacement incarnation.
    pub async fn retire_doc(&self, token: &DocToken, owner: impl Into<DocOwner>) -> Result<()> {
        self.retire_inner(token, owner.into(), None).await
    }

    /// Retire one member of a document family.
    pub async fn retire_doc_family(
        &self,
        token: &DocToken,
        owner: impl Into<DocOwner>,
        key: &str,
    ) -> Result<()> {
        self.retire_inner(token, owner.into(), Some(key)).await
    }

    async fn retire_inner(
        &self,
        token: &DocToken,
        owner: DocOwner,
        key: Option<&str>,
    ) -> Result<()> {
        self.assert_open()?;
        let definition = token.definition.clone();
        let resolved = resolve_address(&definition, owner, key)?;
        let entry = {
            let mut state = self.inner.state.lock();
            if let Some(latest) = state.latest_document_by_address.get(&resolved.id) {
                let mut entry_state = latest.state.lock();
                if entry_state.retire_on_commit {
                    return Ok(());
                }
                if let Some(DocumentTarget::ForkCopy { record, .. }) = &entry_state.target {
                    check_record_scope(&definition, record)?;
                    entry_state.retire_on_commit = true;
                    return Ok(());
                }
                if entry_state.has_draft {
                    // Retirement of an acquired draft persists its final content before retirement. An
                    // acquisition still in flight is a tracked operation, so settlement waits for it.
                    entry_state.retire_on_commit = true;
                    return Ok(());
                }
            }
            let entry = Arc::new(DocEntry {
                address_id: resolved.id.clone(),
                address: resolved.address.clone(),
                draft: OnceCell::new(),
                state: Mutex::new(DocEntryState {
                    definition: Some(definition.clone()),
                    target: None,
                    change: None,
                    prepared: None,
                    retire_on_commit: true,
                    has_draft: false,
                }),
            });
            state.documents.push(entry.clone());
            state
                .latest_document_by_address
                .insert(entry.address_id.clone(), entry.clone());
            entry
        };
        let _op = self.track();
        self.find_retirement(&entry, &definition).await
    }

    async fn acquire(
        &self,
        entry: &Arc<DocEntry>,
        definition: &Arc<DocDefinition>,
        seed: Option<&JsonValue>,
        skip_load: bool,
    ) -> Result<DocDraft> {
        let loaded = if skip_load {
            None
        } else {
            self.inner
                .host
                .load_document(
                    definition,
                    &entry.address_id,
                    &entry.address,
                    self.context(),
                )
                .await?
        };
        self.assert_open()?;
        if let Some(loaded) = loaded {
            check_stored_record_scope(definition, &loaded.record)?;
            check_record_version(
                definition,
                loaded.record.id,
                &loaded.record.kind,
                loaded.stored_version(),
            )?;
            let change = loaded.tracker.begin_change();
            let draft = change.draft();
            let mut state = entry.state.lock();
            state.target = Some(DocumentTarget::Loaded(loaded));
            state.change = Some(change);
            return Ok(draft);
        }
        match entry.address.scope {
            DocumentScope::Conversation { conversation_id } => {
                self.require_conversation(conversation_id).await?
            }
            DocumentScope::Task { task_id } => {
                let task = self.current_task(task_id).await?;
                let Some(task) = task else {
                    return Err(Error::msg(format!("Task {task_id} does not exist")));
                };
                if task.state.status() == TaskStatus::Terminal {
                    return Err(Error::msg(format!("Task {task_id} is terminal")));
                }
            }
            DocumentScope::Session => {}
        }
        self.assert_open()?;
        let value = definition.initial(seed)?;
        let id = mint::<DocumentId>(self.storage()).await?;
        self.assert_open()?;
        let tracker = TrackedDoc::new(value);
        let change = tracker.begin_change();
        let draft = change.draft();
        let mut state = entry.state.lock();
        state.target = Some(DocumentTarget::Created {
            record: document_create(definition, &entry.address, id),
            version: definition.version,
            tracker,
        });
        state.change = Some(change);
        Ok(draft)
    }

    async fn acquire_fork_copy(
        &self,
        entry: &Arc<DocEntry>,
        definition: &Arc<DocDefinition>,
    ) -> Result<DocDraft> {
        let (record, source) = match &entry.state.lock().target {
            Some(DocumentTarget::ForkCopy { record, source }) => (record.clone(), *source),
            _ => return Err(Error::msg("Fork copy target is missing")),
        };
        let stored = self
            .storage()
            .document(source.id, source.at, self.context())
            .await?;
        self.assert_open()?;
        let Some(stored) = stored else {
            return Err(Error::msg(format!(
                "Fork source document {} cannot be read",
                source.id
            )));
        };
        if !matches!(stored.record.scope, DocumentScope::Conversation { .. })
            || stored.record.kind != record.kind
            || stored.record.key != record.key
            || stored.record.history != record.history
            || stored.record.fork != record.fork
        {
            return Err(Error::msg(format!(
                "Fork source document {} does not match the copied record",
                source.id
            )));
        }
        let value = materialize_document_value(definition, &record, stored.version, stored.value)?;
        let tracker = TrackedDoc::new(value);
        let change = tracker.begin_change();
        let draft = change.draft();
        let mut state = entry.state.lock();
        state.definition = Some(definition.clone());
        state.target = Some(DocumentTarget::Created {
            record,
            version: definition.version,
            tracker,
        });
        state.change = Some(change);
        Ok(draft)
    }

    async fn find_retirement(
        &self,
        entry: &Arc<DocEntry>,
        definition: &Arc<DocDefinition>,
    ) -> Result<()> {
        let record = match self.inner.host.cached(&entry.address_id) {
            Some(cached) => Some(cached.record.clone()),
            None => {
                self.storage()
                    .find_document(
                        &entry.address,
                        crate::types::DocumentPoint::Current,
                        self.context(),
                    )
                    .await?
            }
        };
        self.assert_open()?;
        let Some(record) = record else {
            return Ok(());
        };
        check_stored_record_scope(definition, &record)?;
        entry.state.lock().target = Some(DocumentTarget::RetireOnly(record));
        Ok(())
    }

    // ─── Settlement ───────────────────────────────────────────────────────────────────────────

    /// Seal after callback failure: abort every change and observe every pending operation.
    pub(crate) async fn settle_failure(&self) {
        self.inner.state.lock().sealed = true;
        self.abort_changes();
        self.drain().await;
    }

    /// Seal after callback success, prepare every open change and assemble the atomic batch. Any failure
    /// aborts every change before Storage admission.
    pub(crate) async fn settle_success(&self) -> Result<Vec<StorageWrite>> {
        self.inner.state.lock().sealed = true;
        if self.inner.pending.load(Ordering::Acquire) > 0 {
            self.abort_changes();
            self.drain().await;
            return Err(Error::msg(
                "Session commit callback settled before its pending Tx operations",
            ));
        }
        let result = async {
            // Synchronously prepare every open change; this revokes every draft.
            let documents: Vec<Arc<DocEntry>> = self.inner.state.lock().documents.clone();
            for document in &documents {
                let mut state = document.state.lock();
                if let Some(mut change) = state.change.take() {
                    state.prepared = Some(change.prepare()?);
                }
            }
            self.assemble().await
        }
        .await;
        if result.is_err() {
            self.abort_changes();
        }
        result
    }

    /// Abort every prepared change after Storage failure or when no write is required.
    pub(crate) fn discard(&self) {
        self.abort_changes();
    }

    async fn drain(&self) {
        loop {
            let notified = self.inner.drained.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.inner.pending.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }

    fn abort_changes(&self) {
        let documents: Vec<Arc<DocEntry>> = self.inner.state.lock().documents.clone();
        for document in documents {
            let mut state = document.state.lock();
            if let Some(change) = state.change.as_mut() {
                change.abort();
            }
            state.change = None;
            state.prepared = None;
        }
    }

    /// Adopt every prepared change by pointer swap after Storage success and describe the publication.
    pub(crate) fn adopt(&self, seq: Seq) -> Result<Vec<DocumentCommitChange>> {
        let mut publications = Vec::new();
        let mut state = self.inner.state.lock();
        for plan in state.plans.iter_mut() {
            let committed = matches!(plan.record, PlanRecord::Committed(_));
            let mut record = match &plan.record {
                PlanRecord::Committed(record) => record.clone(),
                PlanRecord::New(create) => create.stamp(seq, false),
            };
            if plan.retire {
                record.retired_at = Some(seq);
            }
            let publish_flag = publishes(plan);
            let content_kind = plan.content.as_ref().map(|content| match content {
                StorageWrite::DocumentChange { content, .. } => Some(content.is_base()),
                _ => None,
            });
            if let Some(change) = plan.change.as_mut() {
                let adopt = if change.loaded.is_none() {
                    !plan.retire
                } else {
                    !change.ops.is_empty()
                };
                if adopt {
                    if let Some(prepared) = change.prepared.take() {
                        change.tracker.adopt(prepared)?;
                    }
                } else {
                    change.prepared = None;
                }
                match &change.loaded {
                    Some(loaded) => {
                        loaded.advance_stored_version(change.version);
                        if let Some(Some(is_base)) = content_kind {
                            if is_base {
                                loaded.reset_deltas();
                            } else {
                                loaded.add_delta();
                            }
                        }
                    }
                    None if !plan.retire => {
                        self.inner.host.install(Arc::new(LoadedDocument::new(
                            plan.address_id.clone(),
                            record.clone(),
                            change.version,
                            change.version,
                            0,
                            change.tracker.clone(),
                        )));
                    }
                    None => {}
                }
            }
            let conversation_id = plan.conversation_id;
            if plan.retire {
                if committed {
                    self.inner.host.evict(&plan.address_id, record.id);
                }
                publications.push(DocumentCommitChange::Document {
                    record,
                    conversation_id,
                    version: None,
                    value: None,
                    ops: Vec::new(),
                });
            } else if let Some(StorageWrite::DocumentCopy { source, .. }) = &plan.content {
                publications.push(DocumentCommitChange::Copy {
                    record,
                    conversation_id: conversation_id.expect("a copy publishes its conversation"),
                    source: *source,
                });
            } else if let Some(change) = &plan.change {
                if publish_flag {
                    let ops = if change.loaded.is_none() {
                        Vec::new()
                    } else {
                        change.ops.clone()
                    };
                    publications.push(DocumentCommitChange::Document {
                        record,
                        conversation_id,
                        version: Some(change.version),
                        value: Some(change.value.clone()),
                        ops,
                    });
                }
            }
        }
        Ok(publications)
    }

    async fn assemble(&self) -> Result<Vec<StorageWrite>> {
        let storage = self.storage();
        // Plan every staged document.
        let documents: Vec<Arc<DocEntry>> = self.inner.state.lock().documents.clone();
        let mut plans: Vec<DocumentPlan> = Vec::new();
        for document in &documents {
            if let Some(plan) = plan_document(document) {
                plans.push(plan);
            }
        }
        {
            let state = self.inner.state.lock();
            reject_fork_source_writes(&state, &plans)?;
        }
        self.validate_owners().await?;
        let replaced: Vec<(TaskId, ConversationId)> = {
            let state = self.inner.state.lock();
            state
                .tasks_by_id
                .iter()
                .filter_map(|(id, task)| match &task.write {
                    Some(write) if !write.create => Some((*id, write.record.conversation_id)),
                    _ => None,
                })
                .collect()
        };
        for (id, conversation_id) in replaced {
            let committed = self.committed_task(id).await?;
            let Some(committed) = committed else {
                return Err(Error::msg(format!("Task {id} does not exist")));
            };
            if committed.state.status() == TaskStatus::Terminal {
                return Err(Error::msg(format!("Task {id} is already terminal")));
            }
            if committed.conversation_id != conversation_id {
                return Err(Error::msg(format!("Task {id} cannot change conversations")));
            }
        }

        // Terminal settlement retires every task document, including ones created by this transaction.
        let (terminal_task_ids, created_tasks): (Vec<TaskId>, HashSet<TaskId>) = {
            let state = self.inner.state.lock();
            let terminal = state
                .tasks_by_id
                .iter()
                .filter_map(|(id, task)| match &task.write {
                    Some(write) if write.record.state.status() == TaskStatus::Terminal => Some(*id),
                    _ => None,
                })
                .collect();
            let created = state
                .tasks_by_id
                .iter()
                .filter(|(_, task)| task.write.as_ref().is_some_and(|write| write.create))
                .map(|(id, _)| *id)
                .collect();
            (terminal, created)
        };
        if !terminal_task_ids.is_empty() {
            let terminal_set: HashSet<TaskId> = terminal_task_ids.iter().copied().collect();
            let mut retiring: HashSet<DocumentId> = HashSet::new();
            for plan in plans.iter_mut() {
                if let DocumentScope::Task { task_id } = plan.record.scope() {
                    if terminal_set.contains(&task_id) {
                        plan.retire = true;
                        retiring.insert(plan.record.id());
                    }
                }
            }
            for task_id in &terminal_task_ids {
                if created_tasks.contains(task_id) {
                    continue;
                }
                let query = DocumentQuery {
                    scope: DocumentScope::Task { task_id: *task_id },
                    at: crate::types::DocumentPoint::Current,
                    kind: None,
                };
                let mut cursor: Option<Cursor> = None;
                loop {
                    let page = storage
                        .scan_documents(
                            &query,
                            INTERNAL_SCAN_PAGE_SIZE,
                            cursor.as_ref(),
                            self.context(),
                        )
                        .await?;
                    for record in page.items {
                        if retiring.contains(&record.id) {
                            continue;
                        }
                        retiring.insert(record.id);
                        plans.push(DocumentPlan {
                            address_id: address_id(&record.address()),
                            record: PlanRecord::Committed(record),
                            retire: true,
                            content: None,
                            change: None,
                            conversation_id: None,
                        });
                    }
                    cursor = page.next;
                    if cursor.is_none() {
                        break;
                    }
                }
            }
        }

        // Resolve publication ownership before Storage admission so adoption remains synchronous.
        for index in 0..plans.len() {
            if !publishes(&plans[index]) {
                continue;
            }
            match plans[index].record.scope() {
                DocumentScope::Conversation { conversation_id } => {
                    plans[index].conversation_id = Some(conversation_id);
                }
                DocumentScope::Task { task_id } => {
                    let known = {
                        let mut state = self.inner.state.lock();
                        state
                            .tasks_by_id
                            .get_or_insert_with(task_id, TransactionTask::default)
                            .publication_conversation_id
                    };
                    let conversation_id = match known {
                        Some(conversation_id) => Some(conversation_id),
                        None => {
                            let current = self.current_task(task_id).await?;
                            let conversation_id = current.map(|task| task.conversation_id);
                            if let Some(conversation_id) = conversation_id {
                                let mut state = self.inner.state.lock();
                                state
                                    .tasks_by_id
                                    .get_or_insert_with(task_id, TransactionTask::default)
                                    .publication_conversation_id = Some(conversation_id);
                            }
                            conversation_id
                        }
                    };
                    plans[index].conversation_id = conversation_id;
                }
                DocumentScope::Session => {}
            }
        }

        let changes: Vec<(SubmissionId, SubmissionChange)> =
            self.inner.state.lock().submission_changes.clone();
        for (id, change) in changes {
            let known = self.inner.state.lock().submissions.get(&id).cloned();
            let current = match known {
                Some(current) => current,
                None => storage
                    .submission(id, self.context())
                    .await?
                    .ok_or_else(|| Error::msg(format!("Submission {id} does not exist")))?,
            };
            if let Some(next) = apply_submission_change(&current, &change)? {
                self.inner.state.lock().submissions.insert(id, next);
            }
        }

        let mut state = self.inner.state.lock();
        let mut writes = std::mem::take(&mut state.writes);
        for value in state.submissions.values() {
            writes.push(StorageWrite::Submission {
                value: value.clone(),
            });
        }
        for task in state.tasks_by_id.values() {
            if let Some(write) = &task.write {
                writes.push(StorageWrite::Task {
                    value: write.record.clone(),
                });
            }
        }
        for plan in plans.iter_mut() {
            // Checkpoint predicates run last, after every validation.
            if let (Some(StorageWrite::DocumentChange { id, content }), Some(change)) =
                (&plan.content, &plan.change)
            {
                if let (DocumentContent::Delta { .. }, Some(loaded)) = (content, &change.loaded) {
                    let info = crate::types::CheckpointInfo {
                        deltas_since_base: loaded.deltas_since_base(),
                    };
                    let promote = match (
                        change.definition.as_ref().and_then(|d| d.checkpoint_when()),
                        change.value.as_object(),
                    ) {
                        (Some(predicate), Some(value)) => predicate(value, &change.ops, info),
                        _ => false,
                    };
                    if promote {
                        plan.content = Some(StorageWrite::DocumentChange {
                            id: *id,
                            content: DocumentContent::Base {
                                version: change.version,
                                value: change.value.as_object().cloned().unwrap_or_default(),
                            },
                        });
                    }
                }
            }
            if let Some(content) = &plan.content {
                writes.push(content.clone());
            }
            if plan.retire {
                writes.push(StorageWrite::DocumentRetire {
                    id: plan.record.id(),
                });
            }
        }
        state.plans = plans;
        Ok(writes)
    }

    // ─── Helpers ──────────────────────────────────────────────────────────────────────────────

    /// New owned work needs a live owner, judged on the owner's final candidate: not `completing`, terminal,
    /// or abort-marked. A task therefore cannot create owned work in the commit that finishes it (spec 5.5).
    async fn validate_owners(&self) -> Result<()> {
        let owners: Vec<(&'static str, TaskId)> = {
            let state = self.inner.state.lock();
            let mut owners = Vec::new();
            for write in &state.writes {
                if let StorageWrite::Conversation { value } = write {
                    if let Some(owner) = value.owner {
                        owners.push(("Conversation owner task", owner.task_id));
                    }
                }
            }
            for task in state.tasks_by_id.values() {
                if let Some(write) = &task.write {
                    if write.create {
                        if let Some(owner) = write.record.owner {
                            owners.push(("Task owner", owner));
                        }
                    }
                }
            }
            owners
        };
        for (what, task_id) in owners {
            let Some(task) = self.current_task(task_id).await? else {
                return Err(Error::msg(format!("{what} {task_id} does not exist")));
            };
            let status = task.state.status();
            if matches!(status, TaskStatus::Terminal | TaskStatus::Completing) {
                return Err(Error::msg(format!(
                    "{what} {task_id} is {}",
                    status.as_str()
                )));
            }
            if task.abort_requested {
                return Err(Error::msg(format!("{what} {task_id} is abort-marked")));
            }
        }
        Ok(())
    }

    fn assert_task_documents_open(&self, resolved: &ResolvedAddress) -> Result<()> {
        if let DocumentScope::Task { task_id } = resolved.address.scope {
            let state = self.inner.state.lock();
            let terminal = state
                .tasks_by_id
                .get(&task_id)
                .and_then(|task| task.write.as_ref())
                .is_some_and(|write| write.record.state.status() == TaskStatus::Terminal);
            if terminal {
                return Err(Error::msg(format!("Task {task_id} is terminal")));
            }
        }
        Ok(())
    }

    async fn require_conversation(&self, id: ConversationId) -> Result<()> {
        if self
            .inner
            .state
            .lock()
            .created_conversation_ids
            .contains(&id)
        {
            return Ok(());
        }
        if self
            .storage()
            .conversation(id, self.context())
            .await?
            .is_none()
        {
            return Err(Error::msg(format!("Conversation {id} does not exist")));
        }
        Ok(())
    }

    /// Lifecycle times: `started_at` on the first change to `running`, `ended_at` on the change to `terminal`.
    /// Once set, they carry over from the replaced record; records written before they existed lack them.
    fn stamp_times(&self, mut value: TaskRecord, candidate: Option<&TaskRecord>) -> TaskRecord {
        let status = value.state.status();
        let now = |stamps: bool| {
            if stamps {
                Some(self.inner.host.now())
            } else {
                None
            }
        };
        let started_at = candidate
            .and_then(|candidate| candidate.started_at)
            .or(value.started_at)
            .or_else(|| now(status == TaskStatus::Running));
        let ended_at = candidate
            .and_then(|candidate| candidate.ended_at)
            .or(value.ended_at)
            .or_else(|| now(status == TaskStatus::Terminal));
        value.started_at = started_at;
        value.ended_at = ended_at;
        value
    }

    /// Latest candidate task record, falling back to committed state; not a caller table read.
    async fn current_task(&self, id: TaskId) -> Result<Option<TaskRecord>> {
        let staged = {
            let state = self.inner.state.lock();
            state
                .tasks_by_id
                .get(&id)
                .and_then(|task| task.write.as_ref().map(|write| write.record.clone()))
        };
        match staged {
            Some(record) => Ok(Some(record)),
            None => self.committed_task(id).await,
        }
    }

    async fn committed_task(&self, id: TaskId) -> Result<Option<TaskRecord>> {
        let known = {
            let mut state = self.inner.state.lock();
            state
                .tasks_by_id
                .get_or_insert_with(id, TransactionTask::default)
                .committed
                .clone()
        };
        if let Some(known) = known {
            return Ok(known);
        }
        let read = self.storage().task(id, self.context()).await?;
        let mut state = self.inner.state.lock();
        state
            .tasks_by_id
            .get_or_insert_with(id, TransactionTask::default)
            .committed = Some(read.clone());
        Ok(read)
    }
}

/// Plan of one staged document: its record, content write and prepared change. Retirement is decided later.
fn plan_document(document: &Arc<DocEntry>) -> Option<DocumentPlan> {
    let mut state = document.state.lock();
    let retire = state.retire_on_commit;
    let target = state.target.take()?;
    let address_id = document.address_id.clone();
    match target {
        DocumentTarget::Created {
            record,
            version,
            tracker,
        } => {
            let prepared = state
                .prepared
                .take()
                .expect("a created document was prepared");
            let value = prepared.value.clone();
            let ops = prepared.ops.clone();
            let content = DocumentContent::Base {
                version,
                value: value.as_object().cloned().unwrap_or_default(),
            };
            Some(DocumentPlan {
                address_id,
                record: PlanRecord::New(record.clone()),
                retire,
                content: Some(StorageWrite::DocumentCreate { record, content }),
                change: Some(PlanChange {
                    tracker,
                    prepared: Some(prepared),
                    value,
                    ops,
                    version,
                    loaded: None,
                    definition: None,
                }),
                conversation_id: None,
            })
        }
        DocumentTarget::ForkCopy { record, source } => Some(DocumentPlan {
            address_id,
            record: PlanRecord::New(record.clone()),
            retire,
            content: Some(StorageWrite::DocumentCopy { record, source }),
            change: None,
            conversation_id: None,
        }),
        DocumentTarget::RetireOnly(record) => Some(DocumentPlan {
            address_id,
            record: PlanRecord::Committed(record),
            retire,
            content: None,
            change: None,
            conversation_id: None,
        }),
        DocumentTarget::Loaded(loaded) => {
            let definition = state
                .definition
                .clone()
                .expect("a loaded document has its definition");
            let prepared = state
                .prepared
                .take()
                .expect("a loaded document was prepared");
            let version = definition.version;
            let id = loaded.record.id;
            // A version change stores a base even without operations; otherwise only a change stores a delta.
            let content = if loaded.stored_version() < version {
                Some(StorageWrite::DocumentChange {
                    id,
                    content: DocumentContent::Base {
                        version,
                        value: prepared.value.as_object().cloned().unwrap_or_default(),
                    },
                })
            } else if !prepared.ops.is_empty() {
                Some(StorageWrite::DocumentChange {
                    id,
                    content: DocumentContent::Delta {
                        version,
                        ops: prepared.ops.clone(),
                    },
                })
            } else {
                None
            };
            let value = prepared.value.clone();
            let ops = prepared.ops.clone();
            Some(DocumentPlan {
                address_id,
                record: PlanRecord::Committed(loaded.record.clone()),
                retire,
                content,
                change: Some(PlanChange {
                    tracker: loaded.tracker.clone(),
                    prepared: Some(prepared),
                    value,
                    ops,
                    version,
                    loaded: Some(loaded),
                    definition: Some(definition),
                }),
                conversation_id: None,
            })
        }
    }
}

/// Whether adoption publishes the plan: every creation, copy and retirement, and a loaded incarnation that
/// writes content, which includes a migration-only base so observers of the older shape receive the new value.
fn publishes(plan: &DocumentPlan) -> bool {
    plan.retire
        || plan
            .change
            .as_ref()
            .is_none_or(|change| change.loaded.is_none())
        || plan.content.is_some()
}

fn reject_fork_source_writes(state: &TxState, plans: &[DocumentPlan]) -> Result<()> {
    for plan in plans {
        if plan.content.is_none() && !plan.retire {
            continue;
        }
        let id = plan.record.id();
        if state.fork_source_document_ids.contains(&id) {
            return Err(Error::msg(format!(
                "Cannot change fork source document {id} in the fork transaction"
            )));
        }
        if let DocumentScope::Conversation { conversation_id } = plan.record.scope() {
            if state
                .fork_source_conversation_ids
                .contains(&conversation_id)
                && plan.record.fork() == Some(crate::types::ForkPolicy::Current)
            {
                return Err(Error::msg(format!(
                    "Cannot fork conversation {conversation_id} while changing its current-policy documents"
                )));
            }
        }
    }
    Ok(())
}
