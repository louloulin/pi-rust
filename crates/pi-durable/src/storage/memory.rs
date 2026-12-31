//! Detached in-memory reference implementation of [`Storage`]. Port of `src/storage/memory.ts`.
//!
//! Reads and retained writes are cloned intentionally, to match the ownership boundary of
//! serialization-backed stores. This is backend conformance, not validation.
//!
//! The core is synchronous behind one `parking_lot::Mutex`; the `Storage` methods are `async` only
//! because the trait is. No lock is ever held across an `.await`. [`MemoryStorage::prepare_commit`] /
//! [`MemoryStorage::apply`] are the two halves of a commit that [`JsonlStorage`](crate::storage::JsonlStorage)
//! uses to validate before it writes and to adopt after it has.

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use parking_lot::Mutex;
use pi_chord::context::Context;
use pi_chord::delta::apply;
use serde_json::Value;

use super::scan::{next_cursor, optional_cursor_after, scan_start, ScanStart};
use crate::error::{Error, Result};
use crate::ids::{ConversationId, DocumentId, EntryId, Seq, SubmissionId, TaskId};
use crate::types::{
    ConversationQuery, ConversationRecord, Cursor, DocumentAddress, DocumentContent,
    DocumentCreate, DocumentPoint, DocumentQuery, DocumentRecord, DocumentScope, EntryQuery,
    EntryRecord, Page, ScanOrder, Storage, StorageWrite, StoredDocument, StoredEntry,
    SubmissionQuery, SubmissionRecord, SubmissionStatus, TaskQuery, TaskRecord, TaskStatus,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TableName {
    Conversation,
    Entry,
    Task,
    Submission,
    Document,
}

impl TableName {
    fn as_str(self) -> &'static str {
        match self {
            TableName::Conversation => "conversation",
            TableName::Entry => "entry",
            TableName::Task => "task",
            TableName::Submission => "submission",
            TableName::Document => "document",
        }
    }
}

#[derive(Clone)]
struct DocumentRevision {
    content: DocumentContent,
    seq: Seq,
}

struct StoredDocumentState {
    record: DocumentRecord,
    revisions: Vec<DocumentRevision>,
}

#[derive(Default)]
struct DocumentAddressIndex {
    ids: Vec<u64>,
    current_id: Option<u64>,
}

#[derive(Clone, Default)]
struct DocumentAction {
    create: Option<DocumentCreate>,
    content: Option<DocumentContent>,
    retire: bool,
}

const TASK_STATUSES: [TaskStatus; 5] = [
    TaskStatus::Pending,
    TaskStatus::Running,
    TaskStatus::Waiting,
    TaskStatus::Completing,
    TaskStatus::Terminal,
];
const SUBMISSION_STATUSES: [SubmissionStatus; 4] = [
    SubmissionStatus::Queued,
    SubmissionStatus::Placed,
    SubmissionStatus::Done,
    SubmissionStatus::Unanswered,
];

fn task_status_index(status: TaskStatus) -> usize {
    TASK_STATUSES
        .iter()
        .position(|candidate| *candidate == status)
        .unwrap_or(0)
}

fn submission_status_index(status: SubmissionStatus) -> usize {
    SUBMISSION_STATUSES
        .iter()
        .position(|candidate| *candidate == status)
        .unwrap_or(0)
}

struct State {
    record_types: HashMap<u64, TableName>,
    conversations: HashMap<u64, ConversationRecord>,
    conversation_ids: Vec<u64>,
    conversation_ids_by_owner_conversation: HashMap<u64, Vec<u64>>,
    conversation_ids_by_owner_task: HashMap<u64, Vec<u64>>,
    entries: HashMap<u64, EntryRecord>,
    entry_ids: HashMap<u64, Vec<u64>>,
    head_entry_ids: HashMap<u64, Vec<u64>>,
    entry_commit_seqs: HashMap<u64, Seq>,
    tasks: HashMap<u64, TaskRecord>,
    task_ids: Vec<u64>,
    task_ids_by_status: [Vec<u64>; 5],
    submissions: HashMap<u64, SubmissionRecord>,
    submission_ids: Vec<u64>,
    submission_ids_by_status: [Vec<u64>; 4],
    submission_ids_by_request: HashMap<u64, HashMap<String, u64>>,
    documents: HashMap<u64, StoredDocumentState>,
    document_addresses: HashMap<String, DocumentAddressIndex>,
    document_ids_by_scope: HashMap<String, Vec<u64>>,
    next_id: u64,
    next_seq: u64,
    closed: bool,
}

impl State {
    fn new() -> Self {
        State {
            record_types: HashMap::new(),
            conversations: HashMap::new(),
            conversation_ids: Vec::new(),
            conversation_ids_by_owner_conversation: HashMap::new(),
            conversation_ids_by_owner_task: HashMap::new(),
            entries: HashMap::new(),
            entry_ids: HashMap::new(),
            head_entry_ids: HashMap::new(),
            entry_commit_seqs: HashMap::new(),
            tasks: HashMap::new(),
            task_ids: Vec::new(),
            task_ids_by_status: Default::default(),
            submissions: HashMap::new(),
            submission_ids: Vec::new(),
            submission_ids_by_status: Default::default(),
            submission_ids_by_request: HashMap::new(),
            documents: HashMap::new(),
            document_addresses: HashMap::new(),
            document_ids_by_scope: HashMap::new(),
            next_id: 2,
            next_seq: 1,
            closed: false,
        }
    }
}

// ─── sorted-ID helpers ────────────────────────────────────────────────────────────────────────

/// First index whose ID is not below `target`.
fn lower_bound(ids: &[u64], target: i64) -> usize {
    ids.partition_point(|id| (*id as i64) < target)
}

/// First index whose ID is above `target`.
fn upper_bound(ids: &[u64], target: i64) -> usize {
    ids.partition_point(|id| (*id as i64) <= target)
}

fn insert_sorted(ids: &mut Vec<u64>, id: u64) {
    if ids.last().is_none_or(|last| *last < id) {
        ids.push(id);
    } else {
        let index = lower_bound(ids, id as i64);
        ids.insert(index, id);
    }
}

fn remove_sorted(ids: &mut Vec<u64>, id: u64) {
    let index = lower_bound(ids, id as i64);
    if ids.get(index) == Some(&id) {
        ids.remove(index);
    }
}

fn insert_map_id<K: std::hash::Hash + Eq>(index: &mut HashMap<K, Vec<u64>>, key: K, id: u64) {
    insert_sorted(index.entry(key).or_default(), id);
}

fn scope_key(scope: &DocumentScope) -> String {
    match scope {
        DocumentScope::Session => Value::Array(vec![Value::from("session")]).to_string(),
        DocumentScope::Conversation { conversation_id } => Value::Array(vec![
            Value::from("conversation"),
            Value::from(conversation_id.0),
        ])
        .to_string(),
        DocumentScope::Task { task_id } => {
            Value::Array(vec![Value::from("task"), Value::from(task_id.0)]).to_string()
        }
    }
}

fn address_key(address: &DocumentAddress) -> String {
    let tail = match &address.key {
        None => Value::Array(vec![Value::from("singleton")]),
        Some(key) => Value::Array(vec![Value::from("family"), Value::from(key.clone())]),
    };
    Value::Array(vec![
        Value::from(address.kind.clone()),
        Value::from(scope_key(&address.scope)),
        tail,
    ])
    .to_string()
}

fn is_alive_at(record: &DocumentRecord, at: DocumentPoint) -> bool {
    match at {
        DocumentPoint::Current => record.retired_at.is_none(),
        DocumentPoint::At(seq) => {
            record.created_at <= seq && record.retired_at.is_none_or(|retired| seq < retired)
        }
    }
}

/// Records with a numeric ID, for paging.
trait HasId {
    fn id_number(&self) -> u64;
}

macro_rules! has_id {
    ($($ty:ty),*) => {$(impl HasId for $ty { fn id_number(&self) -> u64 { self.id.0 } })*};
}
has_id!(
    ConversationRecord,
    EntryRecord,
    TaskRecord,
    SubmissionRecord,
    DocumentRecord
);

fn page<T: HasId + Clone>(values: Vec<&T>, limit: usize, order: ScanOrder) -> Page<T> {
    let more = values.len() > limit;
    let items: Vec<T> = values.into_iter().take(limit).cloned().collect();
    let next = if more {
        items
            .last()
            .map(|last| next_cursor(last.id_number(), order))
    } else {
        None
    };
    Page { items, next }
}

/// Positions of sorted `ids` in scan order, after the cursor's ID when there is one.
fn scan_indexes(ids: &[u64], start: &ScanStart) -> Vec<usize> {
    match start.order {
        ScanOrder::Ascending => {
            let first = start.after.map_or(0, |after| upper_bound(ids, after));
            (first..ids.len()).collect()
        }
        ScanOrder::Descending => {
            let end = start
                .after
                .map_or(ids.len(), |after| lower_bound(ids, after));
            (0..end).rev().collect()
        }
    }
}

/// A fully validated, detached state mutation whose application performs no fallible preparation.
pub struct PreparedMemoryCommit {
    /// The sequence this commit takes.
    pub seq: Seq,
    writes: Vec<StorageWrite>,
    actions: Vec<(DocumentId, DocumentAction)>,
}

impl PreparedMemoryCommit {
    /// Detached writes for persistence, with every document copy resolved to a create.
    pub fn writes(&self) -> &[StorageWrite] {
        &self.writes
    }
}

/// Detached in-memory reference implementation of [`Storage`].
pub struct MemoryStorage {
    state: Mutex<State>,
}

impl Default for MemoryStorage {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryStorage {
    /// An empty storage.
    pub fn new() -> Self {
        MemoryStorage {
            state: Mutex::new(State::new()),
        }
    }

    /// Validate and detach one commit without changing observable state. `seq` defaults to the next
    /// sequence; an explicit one must strictly increase (recovery replays recorded sequences).
    pub fn prepare_commit(
        &self,
        writes: &[StorageWrite],
        seq: Option<Seq>,
    ) -> Result<PreparedMemoryCommit> {
        let state = self.state.lock();
        assert_open(&state)?;
        let seq = seq.unwrap_or(Seq(state.next_seq));
        if seq.0 < state.next_seq {
            return Err(Error::msg(format!(
                "Commit sequence {seq} does not strictly increase"
            )));
        }
        let detached = resolve_document_copies(&state, writes.to_vec())?;
        check_global_ids(&state, &detached)?;
        let actions = prepare_document_actions(&detached)?;
        check_document_actions(&state, &actions)?;
        Ok(PreparedMemoryCommit {
            seq,
            writes: detached,
            actions,
        })
    }

    /// Adopt a prepared commit: apply its writes and advance the sequence.
    pub fn apply(&self, prepared: PreparedMemoryCommit) -> Seq {
        let mut state = self.state.lock();
        apply_prepared_commit(
            &mut state,
            &prepared.writes,
            &prepared.actions,
            prepared.seq,
        );
        prepared.seq
    }

    /// `prepare_commit(writes, None)` then `apply`, as `commit()` does.
    pub fn commit_sync(&self, writes: &[StorageWrite]) -> Result<Seq> {
        let prepared = self.prepare_commit(writes, None)?;
        Ok(self.apply(prepared))
    }
}

fn assert_open(state: &State) -> Result<()> {
    if state.closed {
        Err(Error::msg("MemoryStorage is closed"))
    } else {
        Ok(())
    }
}

fn materialize_document(
    state: &State,
    id: DocumentId,
    at: DocumentPoint,
) -> Result<Option<StoredDocument>> {
    let Some(stored) = state.documents.get(&id.0) else {
        return Ok(None);
    };
    if at != DocumentPoint::Current && stored.record.is_current_only() {
        return Err(Error::storage_request(format!(
            "Document {id} does not retain historical content"
        )));
    }
    if !is_alive_at(&stored.record, at) {
        return Ok(None);
    }
    let revisions: Vec<&DocumentRevision> = match at {
        DocumentPoint::Current => stored.revisions.iter().collect(),
        DocumentPoint::At(seq) => stored
            .revisions
            .iter()
            .filter(|revision| revision.seq <= seq)
            .collect(),
    };
    let base_index = revisions
        .iter()
        .rposition(|revision| revision.content.is_base());
    let Some(base_index) = base_index else {
        return Err(Error::msg(format!(
            "Document {id} is missing a required base"
        )));
    };
    let DocumentContent::Base { version, value } = &revisions[base_index].content else {
        unreachable!("rposition selected a base");
    };
    let mut current = Value::Object(value.clone());
    for revision in &revisions[base_index + 1..] {
        match &revision.content {
            DocumentContent::Delta {
                version: delta_version,
                ops,
            } if delta_version == version => {
                current = apply(Some(current), ops)?;
            }
            _ => {
                return Err(Error::msg(format!(
                    "Document {id} crosses a stored version boundary without a base"
                )))
            }
        }
    }
    let Value::Object(value) = current else {
        return Err(Error::msg(format!("Document {id} does not hold an object")));
    };
    Ok(Some(StoredDocument {
        record: stored.record.clone(),
        version: *version,
        value,
        deltas_since_base: revisions.len() - base_index - 1,
    }))
}

fn resolve_document_copies(state: &State, writes: Vec<StorageWrite>) -> Result<Vec<StorageWrite>> {
    if !writes
        .iter()
        .any(|write| matches!(write, StorageWrite::DocumentCopy { .. }))
    {
        return Ok(writes);
    }
    let mut changed: HashSet<u64> = HashSet::new();
    for write in &writes {
        match write {
            StorageWrite::DocumentCreate { record, .. }
            | StorageWrite::DocumentCopy { record, .. } => {
                changed.insert(record.id.0);
            }
            StorageWrite::DocumentChange { id, .. } | StorageWrite::DocumentRetire { id } => {
                changed.insert(id.0);
            }
            _ => {}
        }
    }
    writes
        .into_iter()
        .map(|write| {
            let StorageWrite::DocumentCopy { record, source } = write else {
                return Ok(write);
            };
            let resolved = (|| -> Result<StorageWrite> {
                if changed.contains(&source.id.0) {
                    return Err(Error::msg(format!(
                        "Fork source document {} is changed in the copy batch",
                        source.id
                    )));
                }
                let stored =
                    materialize_document(state, source.id, source.at)?.ok_or_else(|| {
                        Error::msg(format!("Fork source document {} cannot be read", source.id))
                    })?;
                if !matches!(stored.record.scope, DocumentScope::Conversation { .. })
                    || !matches!(record.scope, DocumentScope::Conversation { .. })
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
                Ok(StorageWrite::DocumentCreate {
                    record: record.clone(),
                    content: DocumentContent::Base {
                        version: stored.version,
                        value: stored.value,
                    },
                })
            })();
            resolved.map_err(|cause| {
                Error::with_cause(format!("Document copy {} was rejected", record.id), cause)
            })
        })
        .collect()
}

fn check_global_ids(state: &State, writes: &[StorageWrite]) -> Result<()> {
    let mut claimed: HashMap<u64, TableName> = HashMap::new();
    for write in writes {
        let (table, id) = match write {
            StorageWrite::DocumentChange { .. } | StorageWrite::DocumentRetire { .. } => continue,
            StorageWrite::Conversation { value } => (TableName::Conversation, value.id.0),
            StorageWrite::Entry { value } => (TableName::Entry, value.id.0),
            StorageWrite::Task { value } => (TableName::Task, value.id.0),
            StorageWrite::Submission { value } => (TableName::Submission, value.id.0),
            StorageWrite::DocumentCreate { record, .. }
            | StorageWrite::DocumentCopy { record, .. } => (TableName::Document, record.id.0),
        };
        let existing = state.record_types.get(&id).copied();
        let earlier = claimed.get(&id).copied();
        if matches!(
            table,
            TableName::Conversation | TableName::Entry | TableName::Document
        ) {
            if let Some(existing) = existing {
                return Err(Error::msg(format!(
                    "ID {id} already belongs to {}",
                    existing.as_str()
                )));
            }
            if earlier.is_some() {
                return Err(Error::msg(format!("ID {id} is written more than once")));
            }
        } else {
            if let Some(existing) = existing {
                if existing != table {
                    return Err(Error::msg(format!(
                        "ID {id} already belongs to {}",
                        existing.as_str()
                    )));
                }
            }
            if let Some(earlier) = earlier {
                if earlier != table {
                    return Err(Error::msg(format!(
                        "ID {id} is written as two record types"
                    )));
                }
            }
        }
        claimed.insert(id, table);
    }
    Ok(())
}

fn prepare_document_actions(writes: &[StorageWrite]) -> Result<Vec<(DocumentId, DocumentAction)>> {
    let mut actions: Vec<(DocumentId, DocumentAction)> = Vec::new();
    let mut positions: HashMap<u64, usize> = HashMap::new();
    for write in writes {
        let id = match write {
            StorageWrite::DocumentCreate { record, .. } => record.id,
            StorageWrite::DocumentChange { id, .. } | StorageWrite::DocumentRetire { id } => *id,
            _ => continue,
        };
        let position = *positions.entry(id.0).or_insert_with(|| {
            actions.push((id, DocumentAction::default()));
            actions.len() - 1
        });
        let action = &mut actions[position].1;
        match write {
            StorageWrite::DocumentCreate { record, content } => {
                if action.create.is_some() || action.content.is_some() {
                    return Err(Error::msg(format!(
                        "Document {id} has more than one content command"
                    )));
                }
                action.create = Some(record.clone());
                action.content = Some(content.clone());
            }
            StorageWrite::DocumentChange { content, .. } => {
                if action.content.is_some() {
                    return Err(Error::msg(format!(
                        "Document {id} has more than one content command"
                    )));
                }
                action.content = Some(content.clone());
            }
            StorageWrite::DocumentRetire { .. } => {
                if action.retire {
                    return Err(Error::msg(format!(
                        "Document {id} is retired more than once"
                    )));
                }
                action.retire = true;
            }
            _ => {}
        }
    }
    Ok(actions)
}

fn check_document_actions(state: &State, actions: &[(DocumentId, DocumentAction)]) -> Result<()> {
    let mut live_counts: HashMap<String, i64> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for (id, action) in actions {
        let existing = state.documents.get(&id.0);
        if action.create.is_none() && existing.is_none() {
            return Err(Error::msg(format!("Unknown document: {id}")));
        }
        if action.create.is_some() && existing.is_some() {
            return Err(Error::msg(format!("Document {id} already exists")));
        }
        if existing.is_some_and(|existing| existing.record.retired_at.is_some()) {
            return Err(Error::msg(format!("Document {id} is retired")));
        }
        if let Some(DocumentContent::Delta { version, .. }) = &action.content {
            let previous = existing.and_then(|existing| existing.revisions.last());
            let Some(previous) = previous else {
                return Err(Error::msg(format!("Document {id} delta has no base")));
            };
            if previous.content.version() != *version {
                return Err(Error::msg(format!(
                    "Document {id} version transition requires a base"
                )));
            }
        }

        let address = match &action.create {
            Some(create) => create.address(),
            None => existing.expect("checked above").record.address(),
        };
        let key = address_key(&address);
        let current_id = state
            .document_addresses
            .get(&key)
            .and_then(|index| index.current_id);
        let live = live_counts.entry(key.clone()).or_insert_with(|| {
            order.push(key.clone());
            i64::from(current_id.is_some())
        });
        if action.retire && current_id == Some(id.0) {
            *live -= 1;
        }
        if action.create.is_some() && !action.retire {
            *live += 1;
        }
    }
    for key in &order {
        if live_counts[key] > 1 {
            return Err(Error::msg(
                "Document address already has a current incarnation",
            ));
        }
    }
    Ok(())
}

fn apply_prepared_commit(
    state: &mut State,
    writes: &[StorageWrite],
    actions: &[(DocumentId, DocumentAction)],
    seq: Seq,
) {
    for write in writes {
        match write {
            StorageWrite::Conversation { value } => {
                state
                    .record_types
                    .insert(value.id.0, TableName::Conversation);
                state.conversations.insert(value.id.0, value.clone());
                insert_sorted(&mut state.conversation_ids, value.id.0);
                if let Some(owner) = value.owner {
                    insert_map_id(
                        &mut state.conversation_ids_by_owner_conversation,
                        owner.conversation_id.0,
                        value.id.0,
                    );
                    insert_map_id(
                        &mut state.conversation_ids_by_owner_task,
                        owner.task_id.0,
                        value.id.0,
                    );
                }
                state.next_id = state.next_id.max(value.id.0 + 1);
            }
            StorageWrite::Entry { value } => {
                state.record_types.insert(value.id.0, TableName::Entry);
                state.entries.insert(value.id.0, value.clone());
                state.entry_commit_seqs.insert(value.id.0, seq);
                insert_map_id(&mut state.entry_ids, value.conversation_id.0, value.id.0);
                if value.head.is_some() {
                    insert_map_id(
                        &mut state.head_entry_ids,
                        value.conversation_id.0,
                        value.id.0,
                    );
                }
                state.next_id = state.next_id.max(value.id.0 + 1);
            }
            StorageWrite::Task { value } => {
                state.record_types.insert(value.id.0, TableName::Task);
                let new_status = task_status_index(value.state.status());
                match state.tasks.get(&value.id.0) {
                    None => {
                        insert_sorted(&mut state.task_ids, value.id.0);
                        insert_sorted(&mut state.task_ids_by_status[new_status], value.id.0);
                    }
                    Some(previous) => {
                        let old_status = task_status_index(previous.state.status());
                        if old_status != new_status {
                            remove_sorted(&mut state.task_ids_by_status[old_status], value.id.0);
                            insert_sorted(&mut state.task_ids_by_status[new_status], value.id.0);
                        }
                    }
                }
                state.tasks.insert(value.id.0, value.clone());
                state.next_id = state.next_id.max(value.id.0 + 1);
            }
            StorageWrite::Submission { value } => {
                state.record_types.insert(value.id.0, TableName::Submission);
                let new_status = submission_status_index(value.status);
                let previous = state.submissions.get(&value.id.0).cloned();
                match &previous {
                    None => {
                        insert_sorted(&mut state.submission_ids, value.id.0);
                        insert_sorted(&mut state.submission_ids_by_status[new_status], value.id.0);
                    }
                    Some(previous) => {
                        let old_status = submission_status_index(previous.status);
                        if old_status != new_status {
                            remove_sorted(
                                &mut state.submission_ids_by_status[old_status],
                                value.id.0,
                            );
                            insert_sorted(
                                &mut state.submission_ids_by_status[new_status],
                                value.id.0,
                            );
                        }
                    }
                }
                if let Some(previous_request) = previous
                    .as_ref()
                    .and_then(|previous| previous.request_id.as_ref())
                {
                    let conversation = previous
                        .as_ref()
                        .map(|previous| previous.conversation_id.0)
                        .unwrap_or(0);
                    if let Some(requests) = state.submission_ids_by_request.get_mut(&conversation) {
                        if requests.get(previous_request) == Some(&value.id.0) {
                            requests.remove(previous_request);
                            if requests.is_empty() {
                                state.submission_ids_by_request.remove(&conversation);
                            }
                        }
                    }
                }
                state.submissions.insert(value.id.0, value.clone());
                if let Some(request_id) = &value.request_id {
                    state
                        .submission_ids_by_request
                        .entry(value.conversation_id.0)
                        .or_default()
                        .insert(request_id.clone(), value.id.0);
                }
                state.next_id = state.next_id.max(value.id.0 + 1);
            }
            StorageWrite::DocumentCopy { .. } => {
                unreachable!("prepared document copy was not resolved")
            }
            StorageWrite::DocumentCreate { .. }
            | StorageWrite::DocumentChange { .. }
            | StorageWrite::DocumentRetire { .. } => {}
        }
    }
    apply_document_actions(state, actions, seq);
    state.next_seq = seq.0 + 1;
}

fn apply_document_actions(state: &mut State, actions: &[(DocumentId, DocumentAction)], seq: Seq) {
    for (id, action) in actions {
        if let Some(create) = &action.create {
            let record = create.stamp(seq, action.retire);
            let content = action
                .content
                .clone()
                .expect("a create carries its first content");
            let key = address_key(&record.address());
            let scope = scope_key(&record.scope);
            state.record_types.insert(id.0, TableName::Document);
            state.documents.insert(
                id.0,
                StoredDocumentState {
                    record,
                    revisions: vec![DocumentRevision { content, seq }],
                },
            );
            insert_sorted(
                &mut state.document_addresses.entry(key).or_default().ids,
                id.0,
            );
            insert_sorted(state.document_ids_by_scope.entry(scope).or_default(), id.0);
            state.next_id = state.next_id.max(id.0 + 1);
        } else if let Some(content) = &action.content {
            let stored = state
                .documents
                .get_mut(&id.0)
                .expect("checked before apply");
            let revision = DocumentRevision {
                content: content.clone(),
                seq,
            };
            if revision.content.is_base() && stored.record.is_current_only() {
                stored.revisions = vec![revision];
            } else {
                stored.revisions.push(revision);
            }
        }

        let stored = state
            .documents
            .get_mut(&id.0)
            .expect("document exists after create");
        if action.retire && action.create.is_none() {
            stored.record.retired_at = Some(seq);
        }
        if action.retire && stored.record.is_current_only() {
            stored.revisions.clear();
        }
        if action.create.is_some() || action.retire {
            let key = address_key(&stored.record.address());
            let address = state
                .document_addresses
                .get_mut(&key)
                .expect("address indexed on create");
            if action.retire && address.current_id == Some(id.0) {
                address.current_id = None;
            }
            if action.create.is_some() && !action.retire {
                address.current_id = Some(id.0);
            }
        }
    }
}

// ─── visible entries ──────────────────────────────────────────────────────────────────────────

fn assert_known(state: &State, conversation_id: ConversationId) -> Result<()> {
    if state.conversations.contains_key(&conversation_id.0) {
        Ok(())
    } else {
        Err(Error::storage_request(format!(
            "Unknown conversation: {conversation_id}"
        )))
    }
}

/// Visit visible entries newest first; `visit` returns false to stop.
fn walk_visible_descending(
    state: &State,
    conversation_id: ConversationId,
    min_entry_id: i64,
    max_entry_id: i64,
    visit: &mut dyn FnMut(&EntryRecord) -> bool,
) -> Result<()> {
    assert_known(state, conversation_id)?;
    let mut current = conversation_id.0;
    let mut upper = max_entry_id;
    loop {
        let ids = state
            .entry_ids
            .get(&current)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut index = upper_bound(ids, upper);
        while index > 0 {
            index -= 1;
            let id = ids[index];
            if (id as i64) < min_entry_id {
                break;
            }
            if !visit(&state.entries[&id]) {
                return Ok(());
            }
        }
        let conversation = &state.conversations[&current];
        let Some(parent) = conversation.parent else {
            return Ok(());
        };
        upper = upper.min(parent.at.0 as i64);
        if upper < min_entry_id {
            return Ok(());
        }
        current = parent.conversation_id.0;
    }
}

/// Visit visible entries oldest first: the fork chain's segments from the root conversation forward.
fn walk_visible_ascending(
    state: &State,
    conversation_id: ConversationId,
    min_entry_id: i64,
    max_entry_id: i64,
    visit: &mut dyn FnMut(&EntryRecord) -> bool,
) -> Result<()> {
    assert_known(state, conversation_id)?;
    let mut segments: Vec<(u64, i64)> = Vec::new();
    let mut current = conversation_id.0;
    let mut upper = max_entry_id;
    loop {
        segments.push((current, upper));
        let conversation = &state.conversations[&current];
        let Some(parent) = conversation.parent else {
            break;
        };
        upper = upper.min(parent.at.0 as i64);
        if upper < min_entry_id {
            break;
        }
        current = parent.conversation_id.0;
    }
    for (segment_conversation, segment_upper) in segments.into_iter().rev() {
        let ids = state
            .entry_ids
            .get(&segment_conversation)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for index in lower_bound(ids, min_entry_id)..ids.len() {
            let id = ids[index];
            if (id as i64) > segment_upper {
                break;
            }
            if !visit(&state.entries[&id]) {
                return Ok(());
            }
        }
    }
    Ok(())
}

#[async_trait]
impl Storage for MemoryStorage {
    async fn commit(&self, writes: &[StorageWrite], _context: &Context) -> Result<Seq> {
        self.commit_sync(writes)
    }

    async fn mint_id(&self) -> Result<u64> {
        let mut state = self.state.lock();
        assert_open(&state)?;
        if state.next_id > crate::ids::MAX_SAFE_INTEGER {
            return Err(Error::msg("ID space is exhausted"));
        }
        let id = state.next_id;
        state.next_id += 1;
        Ok(id)
    }

    async fn conversation(
        &self,
        id: ConversationId,
        _context: &Context,
    ) -> Result<Option<ConversationRecord>> {
        let state = self.state.lock();
        assert_open(&state)?;
        Ok(state.conversations.get(&id.0).cloned())
    }

    async fn scan_conversations(
        &self,
        query: &ConversationQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        _context: &Context,
    ) -> Result<Page<ConversationRecord>> {
        let state = self.state.lock();
        assert_open(&state)?;
        let empty: Vec<u64> = Vec::new();
        let ids: &Vec<u64> = if let Some(task) = query.owner_task_id {
            state
                .conversation_ids_by_owner_task
                .get(&task.0)
                .unwrap_or(&empty)
        } else if let Some(conversation) = query.owner_conversation_id {
            state
                .conversation_ids_by_owner_conversation
                .get(&conversation.0)
                .unwrap_or(&empty)
        } else {
            &state.conversation_ids
        };
        let start = scan_start(query.order, cursor, ScanOrder::Ascending)?;
        let mut values: Vec<&ConversationRecord> = Vec::new();
        for index in scan_indexes(ids, &start) {
            if values.len() > limit {
                break;
            }
            let value = &state.conversations[&ids[index]];
            if let Some(owner) = query.owner_conversation_id {
                if value.owner.map(|candidate| candidate.conversation_id) != Some(owner) {
                    continue;
                }
            }
            values.push(value);
        }
        Ok(page(values, limit, start.order))
    }

    async fn entry(&self, id: EntryId, _context: &Context) -> Result<Option<StoredEntry>> {
        let state = self.state.lock();
        assert_open(&state)?;
        Ok(state.entries.get(&id.0).map(|entry| StoredEntry {
            entry: entry.clone(),
            commit_seq: state.entry_commit_seqs[&id.0],
        }))
    }

    async fn visible_entry(
        &self,
        conversation_id: ConversationId,
        id: EntryId,
        _context: &Context,
    ) -> Result<Option<StoredEntry>> {
        let state = self.state.lock();
        assert_open(&state)?;
        let mut found: Option<EntryRecord> = None;
        walk_visible_descending(
            &state,
            conversation_id,
            id.0 as i64,
            id.0 as i64,
            &mut |entry| {
                found = Some(entry.clone());
                false
            },
        )?;
        Ok(found.map(|entry| StoredEntry {
            commit_seq: state.entry_commit_seqs[&entry.id.0],
            entry,
        }))
    }

    async fn find_latest_head_marker(
        &self,
        conversation_id: ConversationId,
        at_or_before_entry_id: Option<EntryId>,
        _context: &Context,
    ) -> Result<Option<EntryRecord>> {
        let state = self.state.lock();
        assert_open(&state)?;
        assert_known(&state, conversation_id)?;
        let mut current = conversation_id.0;
        let mut upper = at_or_before_entry_id.map_or(i64::MAX, |id| id.0 as i64);
        loop {
            let ids = state
                .head_entry_ids
                .get(&current)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let index = upper_bound(ids, upper);
            if index > 0 {
                return Ok(Some(state.entries[&ids[index - 1]].clone()));
            }
            let conversation = &state.conversations[&current];
            let Some(parent) = conversation.parent else {
                return Ok(None);
            };
            upper = upper.min(parent.at.0 as i64);
            current = parent.conversation_id.0;
        }
    }

    async fn scan_entries(
        &self,
        query: &EntryQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        _context: &Context,
    ) -> Result<Page<EntryRecord>> {
        let state = self.state.lock();
        assert_open(&state)?;
        let start = scan_start(query.order, cursor, ScanOrder::Descending)?;
        let mut min = query.min_entry_id.map(|id| id.0 as i64);
        let mut max = query.max_entry_id.map(|id| id.0 as i64);
        // The cursor narrows the bound on the side the scan moves away from.
        if let Some(after) = start.after {
            match start.order {
                ScanOrder::Descending => max = Some(max.unwrap_or(after).min(after - 1)),
                ScanOrder::Ascending => min = Some(min.unwrap_or(after).max(after + 1)),
            }
        }
        let min = min.unwrap_or(i64::MIN);
        let max = max.unwrap_or(i64::MAX);
        let mut visible: Vec<EntryRecord> = Vec::new();
        let mut visit = |entry: &EntryRecord| {
            visible.push(entry.clone());
            visible.len() <= limit
        };
        match start.order {
            ScanOrder::Descending => {
                walk_visible_descending(&state, query.conversation_id, min, max, &mut visit)?
            }
            ScanOrder::Ascending => {
                walk_visible_ascending(&state, query.conversation_id, min, max, &mut visit)?
            }
        }
        Ok(page(visible.iter().collect(), limit, start.order))
    }

    async fn task(&self, id: TaskId, _context: &Context) -> Result<Option<TaskRecord>> {
        let state = self.state.lock();
        assert_open(&state)?;
        Ok(state.tasks.get(&id.0).cloned())
    }

    async fn scan_tasks(
        &self,
        query: &TaskQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        _context: &Context,
    ) -> Result<Page<TaskRecord>> {
        let state = self.state.lock();
        assert_open(&state)?;
        let start = scan_start(query.order, cursor, ScanOrder::Ascending)?;
        let ids = match query.status {
            None => &state.task_ids,
            Some(status) => &state.task_ids_by_status[task_status_index(status)],
        };
        let mut values: Vec<&TaskRecord> = Vec::new();
        for index in scan_indexes(ids, &start) {
            if values.len() > limit {
                break;
            }
            let value = &state.tasks[&ids[index]];
            if query
                .conversation_id
                .is_some_and(|id| value.conversation_id != id)
            {
                continue;
            }
            if query.kind.as_ref().is_some_and(|kind| &value.kind != kind) {
                continue;
            }
            if query
                .abort_requested
                .is_some_and(|flag| value.abort_requested != flag)
            {
                continue;
            }
            if query
                .background
                .is_some_and(|flag| value.background != flag)
            {
                continue;
            }
            values.push(value);
        }
        Ok(page(values, limit, start.order))
    }

    async fn submission(
        &self,
        id: SubmissionId,
        _context: &Context,
    ) -> Result<Option<SubmissionRecord>> {
        let state = self.state.lock();
        assert_open(&state)?;
        Ok(state.submissions.get(&id.0).cloned())
    }

    async fn scan_submissions(
        &self,
        query: &SubmissionQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        _context: &Context,
    ) -> Result<Page<SubmissionRecord>> {
        let state = self.state.lock();
        assert_open(&state)?;
        let start = scan_start(query.order, cursor, ScanOrder::Ascending)?;
        let ids = match query.status {
            None => &state.submission_ids,
            Some(status) => &state.submission_ids_by_status[submission_status_index(status)],
        };
        let mut values: Vec<&SubmissionRecord> = Vec::new();
        for index in scan_indexes(ids, &start) {
            if values.len() > limit {
                break;
            }
            let value = &state.submissions[&ids[index]];
            if query
                .conversation_id
                .is_some_and(|id| value.conversation_id != id)
            {
                continue;
            }
            values.push(value);
        }
        Ok(page(values, limit, start.order))
    }

    async fn submission_by_request(
        &self,
        conversation_id: ConversationId,
        request_id: &str,
        _context: &Context,
    ) -> Result<Option<SubmissionRecord>> {
        let state = self.state.lock();
        assert_open(&state)?;
        Ok(state
            .submission_ids_by_request
            .get(&conversation_id.0)
            .and_then(|requests| requests.get(request_id))
            .map(|id| state.submissions[id].clone()))
    }

    async fn find_document(
        &self,
        address: &DocumentAddress,
        at: DocumentPoint,
        _context: &Context,
    ) -> Result<Option<DocumentRecord>> {
        let state = self.state.lock();
        assert_open(&state)?;
        let index = state.document_addresses.get(&address_key(address));
        if at == DocumentPoint::Current {
            return Ok(index
                .and_then(|index| index.current_id)
                .map(|id| state.documents[&id].record.clone()));
        }
        for id in index.map(|index| index.ids.as_slice()).unwrap_or(&[]) {
            let record = &state.documents[id].record;
            if is_alive_at(record, at) {
                return Ok(Some(record.clone()));
            }
        }
        Ok(None)
    }

    async fn document(
        &self,
        id: DocumentId,
        at: DocumentPoint,
        _context: &Context,
    ) -> Result<Option<StoredDocument>> {
        let state = self.state.lock();
        assert_open(&state)?;
        materialize_document(&state, id, at)
    }

    async fn scan_documents(
        &self,
        query: &DocumentQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        _context: &Context,
    ) -> Result<Page<DocumentRecord>> {
        let state = self.state.lock();
        assert_open(&state)?;
        let empty: Vec<u64> = Vec::new();
        let ids = state
            .document_ids_by_scope
            .get(&scope_key(&query.scope))
            .unwrap_or(&empty);
        let after = optional_cursor_after(cursor)?;
        let first = after.map_or(0, |after| upper_bound(ids, after));
        let mut values: Vec<&DocumentRecord> = Vec::new();
        let mut index = first;
        while index < ids.len() && values.len() <= limit {
            let record = &state.documents[&ids[index]].record;
            index += 1;
            if query.kind.as_ref().is_some_and(|kind| &record.kind != kind) {
                continue;
            }
            if is_alive_at(record, query.at) {
                values.push(record);
            }
        }
        Ok(page(values, limit, ScanOrder::Ascending))
    }

    async fn close(&self, _context: &Context) -> Result<()> {
        self.state.lock().closed = true;
        Ok(())
    }
}

impl MemoryStorage {
    /// Reopen after `close()`, as a fresh process would reopen the same database, keeping every committed
    /// record. A test hook (the TypeScript tests flip the private `closed` flag).
    pub fn reopen(&self) {
        self.state.lock().closed = false;
    }

    /// Materialize a document value synchronously (no context needed).
    pub fn document_sync(
        &self,
        id: DocumentId,
        at: DocumentPoint,
    ) -> Result<Option<StoredDocument>> {
        let state = self.state.lock();
        assert_open(&state)?;
        materialize_document(&state, id, at)
    }
}
