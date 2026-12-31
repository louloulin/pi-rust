//! Port of `src/testing/storage-conformance.ts`: the backend-independent storage suite.
//!
//! Every case of the TypeScript suite is ported one to one under the same name. A failed expectation
//! panics (`assert!` / `assert_eq!`); `rejects.toThrow("...")` becomes [`expect_err_contains`], a substring
//! check on `Error::to_string()`.
//!
//! JS-only semantics are translated to their closest Rust meaning, or kept as the same data check:
//!
//! * "detaches ..." cases: a Rust caller keeps ownership of what it committed and receives owned clones,
//!   so the cases mutate the caller's copy and every returned record and check storage is unaffected.
//! * "detaches prototype-like JSON keys ...": there are no prototypes; the case keeps the data part
//!   (keys named `__proto__`, `constructor` and `toString` are ordinary keys that round-trip).
//! * "keeps indexed string identities lossless": Rust strings cannot hold the lone surrogates the
//!   TypeScript case uses, so it uses two different characters a lossy encoding would conflate
//!   (U+FFFD, which lossy UTF-16 decoders substitute for a lone surrogate, and U+FFFE).

use std::fmt::Debug;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::FutureExt;
use pi_chord::context::{background_context, Context};
use pi_chord::delta::{ops_from_json, Op};
use serde_json::{json, Value};

use super::StorageConformanceCase;
use crate::error::Result;
use crate::ids::{
    ConversationId, DocumentId, EntryId, RecordId, Seq, SubmissionId, TaskId, MAX_SAFE_INTEGER,
};
use crate::types::{
    ConversationQuery, ConversationRecord, Cursor, DocumentAddress, DocumentContent,
    DocumentCopySource, DocumentCreate, DocumentPoint, DocumentQuery, DocumentRecord,
    DocumentScope, EntryQuery, EntryRecord, ForkPolicy, HistoryPolicy, JoinPolicy, JsonObject,
    ScanOrder, Storage, StorageWrite, StoredDocument, SubmissionKind, SubmissionQuery,
    SubmissionRecord, SubmissionStatus, TaskOutcome, TaskOutcomeError, TaskQuery, TaskRecord,
    TaskState, TaskStatus, ROOT_CONVERSATION_ID,
};

type Store = Arc<dyn Storage>;

fn ctx() -> &'static Context {
    background_context()
}

// ─── helpers ──────────────────────────────────────────────────────────────────────────────────

fn ok<T>(result: Result<T>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("unexpected storage error: {error}"),
    }
}

/// `expect(promise).rejects.toThrow(messageIncludes)`.
fn expect_err_contains<T: Debug>(result: Result<T>, needle: &str) {
    match result {
        Ok(value) => panic!("expected an error containing {needle:?}, got Ok({value:?})"),
        Err(error) => {
            let text = error.to_string();
            assert!(
                text.contains(needle),
                "expected error containing {needle:?}, got {text:?}"
            );
        }
    }
}

async fn mint<I: RecordId>(storage: &Store) -> I {
    ok(crate::types::mint::<I>(storage.as_ref()).await)
}

async fn commit(storage: &Store, writes: &[StorageWrite]) -> Seq {
    ok(storage.commit(writes, ctx()).await)
}

fn obj(value: Value) -> JsonObject {
    match value {
        Value::Object(map) => map,
        other => panic!("expected a JSON object, got {other}"),
    }
}

fn parse_ops(value: Value) -> Vec<Op> {
    ops_from_json(&value).expect("valid ops")
}

macro_rules! ids {
    ($items:expr) => {
        $items.iter().map(|item| item.id).collect::<Vec<_>>()
    };
}

fn conversation(id: ConversationId) -> ConversationRecord {
    ConversationRecord {
        id,
        parent: None,
        owner: None,
    }
}

fn w_conversation(record: ConversationRecord) -> StorageWrite {
    StorageWrite::Conversation { value: record }
}

fn w_entry(record: EntryRecord) -> StorageWrite {
    StorageWrite::Entry { value: record }
}

fn w_task(record: TaskRecord) -> StorageWrite {
    StorageWrite::Task { value: record }
}

fn w_submission(record: SubmissionRecord) -> StorageWrite {
    StorageWrite::Submission { value: record }
}

async fn create_root(storage: &Store) -> ConversationId {
    commit(
        storage,
        &[w_conversation(conversation(ROOT_CONVERSATION_ID))],
    )
    .await;
    ROOT_CONVERSATION_ID
}

fn pending_task(id: TaskId, conversation_id: ConversationId) -> TaskRecord {
    pending_task_in_phase(id, conversation_id, "ready")
}

fn pending_task_in_phase(id: TaskId, conversation_id: ConversationId, phase: &str) -> TaskRecord {
    TaskRecord {
        id,
        conversation_id,
        kind: "test.task".to_owned(),
        version: 1,
        input: json!({ "value": id.0 }),
        owner: None,
        background: false,
        abort_requested: false,
        abort_reason: None,
        abandon_on_restart: None,
        started_at: None,
        ended_at: None,
        state: TaskState::Pending {
            checkpoint: json!({ "phase": phase }),
        },
        memos: None,
    }
}

fn entry(id: EntryId, conversation_id: ConversationId) -> EntryRecord {
    entry_of_kind(id, conversation_id, "message")
}

fn entry_of_kind(id: EntryId, conversation_id: ConversationId, kind: &str) -> EntryRecord {
    EntryRecord {
        id,
        conversation_id,
        kind: kind.to_owned(),
        model: None,
        data: None,
        head: None,
        edits: None,
        by_task_id: None,
    }
}

fn marker(id: EntryId, conversation_id: ConversationId, head: EntryId) -> EntryRecord {
    EntryRecord {
        head: Some(head),
        ..entry_of_kind(id, conversation_id, "marker")
    }
}

fn submission(
    id: SubmissionId,
    conversation_id: ConversationId,
    request_id: Option<&str>,
    kind: SubmissionKind,
    status: SubmissionStatus,
) -> SubmissionRecord {
    SubmissionRecord {
        id,
        conversation_id,
        request_id: request_id.map(str::to_owned),
        kind,
        status,
        entry: None,
        answer: None,
        reason: None,
        detail: None,
    }
}

fn queued_input(
    id: SubmissionId,
    conversation_id: ConversationId,
    request_id: Option<&str>,
) -> SubmissionRecord {
    submission(
        id,
        conversation_id,
        request_id,
        SubmissionKind::Input,
        SubmissionStatus::Queued,
    )
}

fn doc_create(
    id: DocumentId,
    kind: &str,
    scope: DocumentScope,
    key: Option<&str>,
    semantics: Option<(HistoryPolicy, ForkPolicy)>,
) -> DocumentCreate {
    DocumentCreate {
        id,
        kind: kind.to_owned(),
        key: key.map(str::to_owned),
        scope,
        history: semantics.map(|(history, _)| history),
        fork: semantics.map(|(_, fork)| fork),
    }
}

fn rewindable(id: DocumentId, kind: &str, conversation_id: ConversationId) -> DocumentCreate {
    doc_create(
        id,
        kind,
        DocumentScope::Conversation { conversation_id },
        None,
        Some((HistoryPolicy::Rewindable, ForkPolicy::AsOf)),
    )
}

fn base(version: u32, value: Value) -> DocumentContent {
    DocumentContent::Base {
        version,
        value: obj(value),
    }
}

fn delta(version: u32, ops: Value) -> DocumentContent {
    DocumentContent::Delta {
        version,
        ops: parse_ops(ops),
    }
}

fn w_create(record: DocumentCreate, content: DocumentContent) -> StorageWrite {
    StorageWrite::DocumentCreate { record, content }
}

fn w_change(id: DocumentId, content: DocumentContent) -> StorageWrite {
    StorageWrite::DocumentChange { id, content }
}

fn w_retire(id: DocumentId) -> StorageWrite {
    StorageWrite::DocumentRetire { id }
}

fn w_copy(record: DocumentCreate, source: DocumentId, at: DocumentPoint) -> StorageWrite {
    StorageWrite::DocumentCopy {
        record,
        source: DocumentCopySource { id: source, at },
    }
}

fn address(kind: &str, scope: DocumentScope, key: Option<&str>) -> DocumentAddress {
    DocumentAddress {
        kind: kind.to_owned(),
        scope,
        key: key.map(str::to_owned),
    }
}

async fn document(storage: &Store, id: DocumentId, at: DocumentPoint) -> Option<StoredDocument> {
    ok(storage.document(id, at, ctx()).await)
}

async fn current_value(storage: &Store, id: DocumentId) -> Option<JsonObject> {
    document(storage, id, DocumentPoint::Current)
        .await
        .map(|stored| stored.value)
}

async fn find_document(
    storage: &Store,
    address: &DocumentAddress,
    at: DocumentPoint,
) -> Option<DocumentRecord> {
    ok(storage.find_document(address, at, ctx()).await)
}

async fn scan_document_ids(
    storage: &Store,
    scope: DocumentScope,
    at: DocumentPoint,
    kind: Option<&str>,
) -> Vec<DocumentId> {
    let query = DocumentQuery {
        scope,
        at,
        kind: kind.map(str::to_owned),
    };
    ids!(ok(storage.scan_documents(&query, 10, None, ctx()).await).items)
}

fn entry_query(conversation_id: ConversationId) -> EntryQuery {
    EntryQuery::new(conversation_id)
}

async fn scan_entries(
    storage: &Store,
    query: &EntryQuery,
    limit: usize,
    cursor: Option<&Cursor>,
) -> crate::types::Page<EntryRecord> {
    ok(storage.scan_entries(query, limit, cursor, ctx()).await)
}

/// A cursor as a caller would persist it: through JSON text.
fn round_trip(cursor: &Cursor) -> Cursor {
    let text = serde_json::to_string(cursor).expect("cursor serializes");
    serde_json::from_str(&text).expect("cursor deserializes")
}

fn case(name: &'static str, run: fn(Store) -> BoxFuture<'static, ()>) -> StorageConformanceCase {
    StorageConformanceCase { name, run }
}

/// Every case of the shared storage suite.
pub fn storage_conformance_cases() -> Vec<StorageConformanceCase> {
    macro_rules! cases {
        ($(($name:expr, $function:ident)),* $(,)?) => {
            vec![$(case($name, |storage| $function(storage).boxed())),*]
        };
    }
    cases![
        ("reserves ID 1 for the immutable root conversation", reserves_root_id),
        (
            "commits mixed table writes atomically and rolls all of them back on failure",
            commits_mixed_writes_atomically
        ),
        ("detaches retained writes and every returned record", detaches_writes_and_reads),
        (
            "detaches prototype-like JSON keys without changing object prototypes",
            detaches_prototype_like_keys
        ),
        ("indexes entries committed out of ID order", indexes_entries_out_of_order),
        (
            "continues an entry cursor below its last item after a newer commit",
            continues_entry_cursor
        ),
        (
            "paginates conversations by opaque cursor in ascending ID order",
            paginates_conversations
        ),
        (
            "filters and pages conversations by durable owner edges",
            filters_conversations_by_owner
        ),
        (
            "scans deep fork history newest-first through every ancestor cap",
            scans_deep_fork_history
        ),
        (
            "scans tables in either ID order and continues a cursor in its order",
            scans_tables_in_either_order
        ),
        (
            "replaces complete task records and pages filtered task scans",
            replaces_task_records
        ),
        (
            "stores owners and scans waiting and completing tasks by status",
            stores_task_owners_and_statuses
        ),
        (
            "indexes request IDs per conversation and replaces complete submission records",
            indexes_request_ids
        ),
        (
            "stores passive write submissions without input-only lifecycle states",
            stores_passive_write_submissions
        ),
        (
            "reconstructs rewindable documents and preserves half-open incarnations",
            reconstructs_rewindable_documents
        ),
        (
            "streams long document tails across root replacement deltas",
            streams_long_document_tails
        ),
        (
            "copies stored document bases independently and rejects ambiguous sources",
            copies_document_bases
        ),
        (
            "uses bases for version transitions and rejects historical reads of current-only documents",
            uses_bases_for_version_transitions
        ),
        (
            "indexes logical addresses and exact-scope scans independently",
            indexes_logical_addresses
        ),
        (
            "keeps document lifecycle failures atomic and gives create-plus-retire an empty lifetime",
            keeps_document_lifecycle_atomic
        ),
        (
            "rolls back record tables and secondary indexes when a document command fails",
            rolls_back_tables_and_indexes
        ),
        ("keeps indexed string identities lossless", keeps_string_identities_lossless),
        (
            "keeps one global record ID namespace and rejects exhausted ID minting",
            keeps_global_id_namespace
        ),
        ("rejects every operation after close", rejects_after_close),
    ]
}

// ─── cases ────────────────────────────────────────────────────────────────────────────────────

async fn reserves_root_id(storage: Store) {
    assert_eq!(mint::<ConversationId>(&storage).await, ConversationId(2));
    assert_eq!(create_root(&storage).await, ROOT_CONVERSATION_ID);
    assert_eq!(
        ok(storage.conversation(ROOT_CONVERSATION_ID, ctx()).await),
        Some(conversation(ROOT_CONVERSATION_ID))
    );
    expect_err_contains(
        storage
            .commit(&[w_conversation(conversation(ROOT_CONVERSATION_ID))], ctx())
            .await,
        &format!("ID {ROOT_CONVERSATION_ID} already belongs to conversation"),
    );
}

async fn commits_mixed_writes_atomically(storage: Store) {
    let root_id = create_root(&storage).await;
    let entry_id = mint::<EntryId>(&storage).await;
    let task_id = mint::<TaskId>(&storage).await;
    let submission_id = mint::<SubmissionId>(&storage).await;
    let task = pending_task(task_id, root_id);
    let input = SubmissionRecord {
        status: SubmissionStatus::Placed,
        entry: Some(entry_id),
        ..queued_input(submission_id, root_id, Some("request-1"))
    };
    let user_entry = EntryRecord {
        data: Some(json!({ "text": "hello" })),
        ..entry_of_kind(entry_id, root_id, "user")
    };
    let initial_seq = commit(
        &storage,
        &[
            w_entry(user_entry.clone()),
            w_task(task.clone()),
            w_submission(input.clone()),
        ],
    )
    .await;

    let stored = ok(storage.entry(entry_id, ctx()).await).expect("entry stored");
    assert_eq!(stored.entry, user_entry);
    assert_eq!(stored.commit_seq, initial_seq);
    assert_eq!(ok(storage.task(task_id, ctx()).await), Some(task.clone()));
    assert_eq!(
        ok(storage.submission(submission_id, ctx()).await),
        Some(input.clone())
    );

    let transient_entry_id = mint::<EntryId>(&storage).await;
    let running_task = TaskRecord {
        state: TaskState::Running {
            checkpoint: json!({ "phase": "effect" }),
        },
        ..task.clone()
    };
    let done_input = SubmissionRecord {
        status: SubmissionStatus::Done,
        answer: Some(transient_entry_id),
        ..input.clone()
    };
    expect_err_contains(
        storage
            .commit(
                &[
                    w_task(running_task),
                    w_submission(done_input),
                    w_entry(entry_of_kind(transient_entry_id, root_id, "assistant")),
                    w_conversation(conversation(root_id)),
                ],
                ctx(),
            )
            .await,
        &format!("ID {root_id} already belongs to conversation"),
    );

    assert_eq!(ok(storage.task(task_id, ctx()).await), Some(task));
    assert_eq!(
        ok(storage.submission(submission_id, ctx()).await),
        Some(input)
    );
    assert_eq!(ok(storage.entry(transient_entry_id, ctx()).await), None);
    let next_entry = mint::<EntryId>(&storage).await;
    let after_rollback_seq = commit(
        &storage,
        &[w_entry(entry_of_kind(
            next_entry,
            root_id,
            "after-rollback",
        ))],
    )
    .await;
    assert!(after_rollback_seq > initial_seq);
}

async fn detaches_writes_and_reads(storage: Store) {
    let root_id = create_root(&storage).await;
    let entry_id = mint::<EntryId>(&storage).await;
    let task_id = mint::<TaskId>(&storage).await;
    let submission_id = mint::<SubmissionId>(&storage).await;
    let mut entry_data = json!({ "nested": [1, 2] });
    let mut checkpoint = json!({ "phase": "ready", "nested": { "count": 1 } });
    let mut detail = json!({ "codes": ["initial"] });
    let stored_entry = EntryRecord {
        data: Some(entry_data.clone()),
        ..entry_of_kind(entry_id, root_id, "note")
    };
    let stored_task = TaskRecord {
        state: TaskState::Pending {
            checkpoint: checkpoint.clone(),
        },
        ..pending_task(task_id, root_id)
    };
    let stored_input = SubmissionRecord {
        status: SubmissionStatus::Unanswered,
        reason: Some("failed".to_owned()),
        detail: Some(detail.clone()),
        ..queued_input(submission_id, root_id, None)
    };
    commit(
        &storage,
        &[
            w_entry(stored_entry),
            w_task(stored_task),
            w_submission(stored_input),
        ],
    )
    .await;

    // The caller keeps ownership of what it committed: changing its copies must not reach storage.
    entry_data["nested"]
        .as_array_mut()
        .expect("array")
        .push(json!(3));
    checkpoint["nested"]["count"] = json!(2);
    detail["codes"]
        .as_array_mut()
        .expect("array")
        .push(json!("mutated"));
    let check_unchanged = |storage: Store| async move {
        let entry = ok(storage.entry(entry_id, ctx()).await)
            .expect("entry")
            .entry;
        assert_eq!(entry.data, Some(json!({ "nested": [1, 2] })));
        let task = ok(storage.task(task_id, ctx()).await).expect("task");
        assert_eq!(
            task.state,
            TaskState::Pending {
                checkpoint: json!({ "phase": "ready", "nested": { "count": 1 } })
            }
        );
        let submission = ok(storage.submission(submission_id, ctx()).await).expect("submission");
        assert_eq!(submission.detail, Some(json!({ "codes": ["initial"] })));
    };
    check_unchanged(storage.clone()).await;

    // Every returned record is an owned clone: changing it must not reach storage.
    let mut read_entry = ok(storage.entry(entry_id, ctx()).await)
        .expect("entry")
        .entry;
    read_entry.data.as_mut().expect("data")["nested"]
        .as_array_mut()
        .expect("array")
        .push(json!(9));
    let mut read_task = ok(storage.task(task_id, ctx()).await).expect("task");
    if let TaskState::Pending { checkpoint } = &mut read_task.state {
        checkpoint["nested"]["count"] = json!(9);
    } else {
        panic!("expected a pending task");
    }
    let mut read_input = ok(storage.submission(submission_id, ctx()).await).expect("submission");
    read_input.detail.as_mut().expect("detail")["codes"]
        .as_array_mut()
        .expect("array")
        .push(json!("read mutation"));

    check_unchanged(storage).await;
}

// TS title mentions object prototypes; Rust has none, so the case checks the data part: keys that are
// special in JS are ordinary keys that survive the round trip and are detached from caller and reader.
async fn detaches_prototype_like_keys(storage: Store) {
    let root_id = create_root(&storage).await;
    let entry_id = mint::<EntryId>(&storage).await;
    let text =
        r#"{"__proto__":{"polluted":false},"constructor":{"label":"stored"},"toString":"value"}"#;
    let mut data: Value = serde_json::from_str(text).expect("valid JSON");
    commit(
        &storage,
        &[w_entry(EntryRecord {
            data: Some(data.clone()),
            ..entry_of_kind(entry_id, root_id, "note")
        })],
    )
    .await;

    data["__proto__"]["polluted"] = json!(true);
    data["constructor"]["label"] = json!("mutated");
    let first_read = ok(storage.entry(entry_id, ctx()).await)
        .expect("entry")
        .entry;
    let mut first_data = first_read.data.expect("data");
    let object = first_data.as_object().expect("object");
    assert!(object.contains_key("__proto__"));
    assert_eq!(object["__proto__"], json!({ "polluted": false }));
    assert_eq!(object["constructor"], json!({ "label": "stored" }));
    assert_eq!(object["toString"], json!("value"));

    first_data["__proto__"]["polluted"] = json!(true);
    let second_read = ok(storage.entry(entry_id, ctx()).await)
        .expect("entry")
        .entry;
    let second_data = second_read.data.expect("data");
    assert_eq!(second_data["__proto__"], json!({ "polluted": false }));
    assert_eq!(second_data["constructor"], json!({ "label": "stored" }));
    assert_eq!(second_data["toString"], json!("value"));
}

async fn indexes_entries_out_of_order(storage: Store) {
    let root_id = create_root(&storage).await;
    commit(
        &storage,
        &[
            w_entry(entry(EntryId(30), root_id)),
            w_entry(entry(EntryId(10), root_id)),
            w_entry(marker(EntryId(20), root_id, EntryId(10))),
        ],
    )
    .await;

    let page = scan_entries(&storage, &entry_query(root_id), 10, None).await;
    assert_eq!(
        ids!(page.items),
        vec![EntryId(30), EntryId(20), EntryId(10)]
    );
    let found = ok(storage.find_latest_head_marker(root_id, None, ctx()).await);
    assert_eq!(found.map(|record| record.id), Some(EntryId(20)));
}

async fn continues_entry_cursor(storage: Store) {
    let root_id = create_root(&storage).await;
    let oldest = mint::<EntryId>(&storage).await;
    let middle = mint::<EntryId>(&storage).await;
    let newest = mint::<EntryId>(&storage).await;
    commit(
        &storage,
        &[
            w_entry(entry(oldest, root_id)),
            w_entry(entry(middle, root_id)),
            w_entry(entry(newest, root_id)),
        ],
    )
    .await;

    let first = scan_entries(&storage, &entry_query(root_id), 2, None).await;
    assert_eq!(ids!(first.items), vec![newest, middle]);
    let appended = mint::<EntryId>(&storage).await;
    commit(&storage, &[w_entry(entry(appended, root_id))]).await;
    let second = scan_entries(&storage, &entry_query(root_id), 2, first.next.as_ref()).await;
    assert_eq!(ids!(second.items), vec![oldest]);
    assert!(second.next.is_none());
}

async fn paginates_conversations(storage: Store) {
    let root_id = create_root(&storage).await;
    let second_id = mint::<ConversationId>(&storage).await;
    let third_id = mint::<ConversationId>(&storage).await;
    commit(
        &storage,
        &[
            w_conversation(conversation(third_id)),
            w_conversation(conversation(second_id)),
        ],
    )
    .await;

    let query = ConversationQuery::default();
    let first = ok(storage.scan_conversations(&query, 2, None, ctx()).await);
    assert_eq!(ids!(first.items), vec![root_id, second_id]);
    let next = first.next.as_ref().expect("a continuation");
    let round_tripped = round_trip(next);
    let second = ok(storage
        .scan_conversations(&query, 2, Some(&round_tripped), ctx())
        .await);
    assert_eq!(ids!(second.items), vec![third_id]);
    assert!(second.next.is_none());
}

async fn filters_conversations_by_owner(storage: Store) {
    use crate::types::ConversationOwner;
    let root_id = create_root(&storage).await;
    let other_owner_id = mint::<ConversationId>(&storage).await;
    let first_task_id = mint::<TaskId>(&storage).await;
    let second_task_id = mint::<TaskId>(&storage).await;
    let first_id = mint::<ConversationId>(&storage).await;
    let second_id = mint::<ConversationId>(&storage).await;
    let third_id = mint::<ConversationId>(&storage).await;
    let owned = |id, conversation_id, task_id| ConversationRecord {
        id,
        parent: None,
        owner: Some(ConversationOwner {
            conversation_id,
            task_id,
        }),
    };
    commit(
        &storage,
        &[
            w_conversation(conversation(other_owner_id)),
            w_conversation(owned(first_id, root_id, first_task_id)),
            w_conversation(owned(second_id, root_id, second_task_id)),
            w_conversation(owned(third_id, other_owner_id, first_task_id)),
        ],
    )
    .await;

    let by_root = ConversationQuery {
        owner_conversation_id: Some(root_id),
        ..Default::default()
    };
    let first = ok(storage.scan_conversations(&by_root, 1, None, ctx()).await);
    assert_eq!(ids!(first.items), vec![first_id]);
    assert!(first.next.is_some());
    let second = ok(storage
        .scan_conversations(&by_root, 1, first.next.as_ref(), ctx())
        .await);
    assert_eq!(ids!(second.items), vec![second_id]);
    assert!(second.next.is_none());

    let by_task = ConversationQuery {
        owner_task_id: Some(first_task_id),
        ..Default::default()
    };
    let found = ok(storage.scan_conversations(&by_task, 10, None, ctx()).await);
    assert_eq!(ids!(found.items), vec![first_id, third_id]);
    let by_both = ConversationQuery {
        owner_conversation_id: Some(root_id),
        owner_task_id: Some(first_task_id),
        ..Default::default()
    };
    let found = ok(storage.scan_conversations(&by_both, 10, None, ctx()).await);
    assert_eq!(ids!(found.items), vec![first_id]);
}

async fn scans_deep_fork_history(storage: Store) {
    use crate::types::ConversationParent;
    let root_id = create_root(&storage).await;
    let root_first = mint::<EntryId>(&storage).await;
    let root_fork_point = mint::<EntryId>(&storage).await;
    let root_excluded_same_commit = mint::<EntryId>(&storage).await;
    let root_entries_seq = commit(
        &storage,
        &[
            w_entry(entry(root_first, root_id)),
            w_entry(marker(root_fork_point, root_id, root_first)),
            w_entry(entry(root_excluded_same_commit, root_id)),
        ],
    )
    .await;
    let forked = |id, conversation_id, at| ConversationRecord {
        id,
        parent: Some(ConversationParent {
            conversation_id,
            at,
        }),
        owner: None,
    };
    let child_id = mint::<ConversationId>(&storage).await;
    commit(
        &storage,
        &[w_conversation(forked(child_id, root_id, root_fork_point))],
    )
    .await;
    let child_fork_point = mint::<EntryId>(&storage).await;
    let child_excluded = mint::<EntryId>(&storage).await;
    commit(
        &storage,
        &[
            w_entry(entry_of_kind(child_fork_point, child_id, "note")),
            w_entry(entry(child_excluded, child_id)),
        ],
    )
    .await;
    let root_excluded_later = mint::<EntryId>(&storage).await;
    commit(&storage, &[w_entry(entry(root_excluded_later, root_id))]).await;
    let grandchild_id = mint::<ConversationId>(&storage).await;
    commit(
        &storage,
        &[w_conversation(forked(
            grandchild_id,
            child_id,
            child_fork_point,
        ))],
    )
    .await;
    let grandchild_head = mint::<EntryId>(&storage).await;
    let grandchild_tail = mint::<EntryId>(&storage).await;
    let grandchild_entries_seq = commit(
        &storage,
        &[
            w_entry(marker(grandchild_head, grandchild_id, grandchild_head)),
            w_entry(entry(grandchild_tail, grandchild_id)),
        ],
    )
    .await;
    let child_excluded_later = mint::<EntryId>(&storage).await;
    commit(&storage, &[w_entry(entry(child_excluded_later, child_id))]).await;

    let query = entry_query(grandchild_id);
    let first = scan_entries(&storage, &query, 2, None).await;
    assert_eq!(ids!(first.items), vec![grandchild_tail, grandchild_head]);
    let second = scan_entries(&storage, &query, 2, first.next.as_ref()).await;
    assert_eq!(ids!(second.items), vec![child_fork_point, root_fork_point]);
    let third = scan_entries(&storage, &query, 2, second.next.as_ref()).await;
    assert_eq!(ids!(third.items), vec![root_first]);
    assert!(third.next.is_none());

    // Oldest first: the root's segment, then each fork's, each capped at the next fork point.
    let ascending = EntryQuery {
        order: Some(ScanOrder::Ascending),
        ..entry_query(grandchild_id)
    };
    let first_up = scan_entries(&storage, &ascending, 2, None).await;
    assert_eq!(ids!(first_up.items), vec![root_first, root_fork_point]);
    let second_up = scan_entries(&storage, &ascending, 2, first_up.next.as_ref()).await;
    assert_eq!(
        ids!(second_up.items),
        vec![child_fork_point, grandchild_head]
    );
    let third_up = scan_entries(&storage, &query, 2, second_up.next.as_ref()).await;
    assert_eq!(ids!(third_up.items), vec![grandchild_tail]);
    assert!(third_up.next.is_none());
    let bounded = EntryQuery {
        min_entry_id: Some(root_fork_point),
        max_entry_id: Some(child_fork_point),
        ..ascending.clone()
    };
    let found = scan_entries(&storage, &bounded, 10, None).await;
    assert_eq!(ids!(found.items), vec![root_fork_point, child_fork_point]);
    let descending = EntryQuery {
        order: Some(ScanOrder::Descending),
        ..entry_query(grandchild_id)
    };
    expect_err_contains(
        storage
            .scan_entries(&descending, 2, first_up.next.as_ref(), ctx())
            .await,
        "cursor",
    );

    let current_marker = ok(storage
        .find_latest_head_marker(grandchild_id, None, ctx())
        .await)
    .expect("marker");
    assert_eq!(current_marker.id, grandchild_head);
    assert_eq!(current_marker.head, Some(grandchild_head));
    let historical_marker = ok(storage
        .find_latest_head_marker(grandchild_id, Some(child_fork_point), ctx())
        .await)
    .expect("marker");
    assert_eq!(historical_marker.id, root_fork_point);
    assert_eq!(historical_marker.head, Some(root_first));
    assert!(ok(storage
        .find_latest_head_marker(grandchild_id, Some(root_first), ctx())
        .await)
    .is_none());

    let active = EntryQuery {
        min_entry_id: current_marker.head,
        ..entry_query(grandchild_id)
    };
    let active_first = scan_entries(&storage, &active, 1, None).await;
    assert_eq!(ids!(active_first.items), vec![grandchild_tail]);
    assert!(active_first.next.is_some());
    let active_second = scan_entries(&storage, &active, 1, active_first.next.as_ref()).await;
    assert_eq!(ids!(active_second.items), vec![grandchild_head]);
    assert!(active_second.next.is_none());

    let historical = EntryQuery {
        min_entry_id: historical_marker.head,
        max_entry_id: Some(child_fork_point),
        ..entry_query(grandchild_id)
    };
    let found = scan_entries(&storage, &historical, 10, None).await;
    assert_eq!(
        ids!(found.items),
        vec![child_fork_point, root_fork_point, root_first]
    );

    let stored = ok(storage.entry(root_first, ctx()).await).expect("entry");
    assert_eq!(stored.entry, entry(root_first, root_id));
    assert_eq!(stored.commit_seq, root_entries_seq);
    assert_eq!(
        ok(storage.entry(root_fork_point, ctx()).await).map(|stored| stored.commit_seq),
        Some(root_entries_seq)
    );
    assert_eq!(
        ok(storage.entry(grandchild_head, ctx()).await).map(|stored| stored.commit_seq),
        Some(grandchild_entries_seq)
    );
    assert_eq!(
        ok(storage.entry(grandchild_tail, ctx()).await).map(|stored| stored.commit_seq),
        Some(grandchild_entries_seq)
    );
    assert!(ok(storage.entry(EntryId(999_999), ctx()).await).is_none());

    let visible = |conversation_id, id| {
        let storage = storage.clone();
        async move { ok(storage.visible_entry(conversation_id, id, ctx()).await) }
    };
    let stored = visible(grandchild_id, root_first).await.expect("visible");
    assert_eq!(stored.entry, entry(root_first, root_id));
    assert_eq!(stored.commit_seq, root_entries_seq);
    assert_eq!(
        visible(grandchild_id, child_fork_point)
            .await
            .map(|stored| stored.entry.conversation_id),
        Some(child_id)
    );
    assert_eq!(
        visible(grandchild_id, grandchild_tail)
            .await
            .map(|stored| stored.commit_seq),
        Some(grandchild_entries_seq)
    );
    assert!(visible(grandchild_id, root_excluded_same_commit)
        .await
        .is_none());
    assert!(visible(grandchild_id, root_excluded_later).await.is_none());
    assert!(visible(grandchild_id, child_excluded).await.is_none());
    assert!(visible(grandchild_id, child_excluded_later).await.is_none());
    assert!(visible(root_id, grandchild_head).await.is_none());
    assert!(visible(grandchild_id, EntryId(999_999)).await.is_none());
    expect_err_contains(
        storage
            .visible_entry(ConversationId(999_999), root_first, ctx())
            .await,
        "Unknown conversation",
    );
    expect_err_contains(
        storage
            .scan_entries(&entry_query(ConversationId(999_999)), 10, None, ctx())
            .await,
        "Unknown conversation",
    );
}

#[derive(Clone, Copy)]
enum Table {
    Conversations,
    Tasks,
    Submissions,
}

async fn scan_table(
    storage: &Store,
    table: Table,
    order: Option<ScanOrder>,
    cursor: Option<&Cursor>,
) -> Result<(Vec<u64>, Option<Cursor>)> {
    Ok(match table {
        Table::Conversations => {
            let query = ConversationQuery {
                order,
                ..Default::default()
            };
            let page = storage.scan_conversations(&query, 2, cursor, ctx()).await?;
            (page.items.iter().map(|item| item.id.0).collect(), page.next)
        }
        Table::Tasks => {
            let query = TaskQuery {
                order,
                ..Default::default()
            };
            let page = storage.scan_tasks(&query, 2, cursor, ctx()).await?;
            (page.items.iter().map(|item| item.id.0).collect(), page.next)
        }
        Table::Submissions => {
            let query = SubmissionQuery {
                order,
                ..Default::default()
            };
            let page = storage.scan_submissions(&query, 2, cursor, ctx()).await?;
            (page.items.iter().map(|item| item.id.0).collect(), page.next)
        }
    })
}

async fn scan_all(storage: &Store, table: Table, order: Option<ScanOrder>) -> Vec<u64> {
    let (mut found, mut next) = ok(scan_table(storage, table, order, None).await);
    while let Some(cursor) = next {
        // A cursor carries its order; the query may omit it.
        let (items, following) =
            ok(scan_table(storage, table, None, Some(&round_trip(&cursor))).await);
        found.extend(items);
        next = following;
    }
    found
}

async fn scans_tables_in_either_order(storage: Store) {
    let root_id = create_root(&storage).await;
    let mut conversation_ids = vec![root_id.0];
    let mut task_ids = Vec::new();
    let mut submission_ids = Vec::new();
    for _ in 0..3 {
        let conversation_id = mint::<ConversationId>(&storage).await;
        let task_id = mint::<TaskId>(&storage).await;
        let submission_id = mint::<SubmissionId>(&storage).await;
        commit(
            &storage,
            &[
                w_conversation(conversation(conversation_id)),
                w_task(pending_task(task_id, root_id)),
                w_submission(queued_input(submission_id, root_id, None)),
            ],
        )
        .await;
        conversation_ids.push(conversation_id.0);
        task_ids.push(task_id.0);
        submission_ids.push(submission_id.0);
    }
    let tables = [
        (Table::Conversations, conversation_ids),
        (Table::Tasks, task_ids),
        (Table::Submissions, submission_ids),
    ];
    for (table, ids) in tables {
        let reversed: Vec<u64> = ids.iter().rev().copied().collect();
        assert_eq!(scan_all(&storage, table, None).await, ids);
        assert_eq!(
            scan_all(&storage, table, Some(ScanOrder::Ascending)).await,
            ids
        );
        assert_eq!(
            scan_all(&storage, table, Some(ScanOrder::Descending)).await,
            reversed
        );
        let (_, descending_next) =
            ok(scan_table(&storage, table, Some(ScanOrder::Descending), None).await);
        let (second, _) = ok(scan_table(
            &storage,
            table,
            Some(ScanOrder::Descending),
            descending_next.as_ref(),
        )
        .await);
        // `slice(2, 4)` clamps to the length.
        assert_eq!(second, reversed[2..reversed.len().min(4)].to_vec());
        match scan_table(
            &storage,
            table,
            Some(ScanOrder::Ascending),
            descending_next.as_ref(),
        )
        .await
        {
            Ok(_) => panic!("a descending cursor must reject an ascending query"),
            Err(error) => assert!(
                error.to_string().contains("cursor"),
                "unexpected error: {error}"
            ),
        }
    }
}

async fn replaces_task_records(storage: Store) {
    let root_id = create_root(&storage).await;
    let first_id = mint::<TaskId>(&storage).await;
    let second_id = mint::<TaskId>(&storage).await;
    let third_id = mint::<TaskId>(&storage).await;
    let first = TaskRecord {
        memos: Some(obj(json!({ "winner": "first" }))),
        ..pending_task(first_id, root_id)
    };
    let second = TaskRecord {
        background: true,
        ..pending_task(second_id, root_id)
    };
    let third = TaskRecord {
        abort_requested: true,
        ..pending_task(third_id, root_id)
    };
    commit(
        &storage,
        &[w_task(first.clone()), w_task(second), w_task(third)],
    )
    .await;

    let running = TaskRecord {
        state: TaskState::Running {
            checkpoint: json!({ "phase": "effect", "attempt": 1 }),
        },
        abort_requested: true,
        ..first.clone()
    };
    commit(&storage, &[w_task(running.clone())]).await;
    assert_eq!(ok(storage.task(first_id, ctx()).await), Some(running));
    // A complete replacement: the memos of the previous record are gone.
    let terminal = TaskRecord {
        id: first_id,
        conversation_id: root_id,
        kind: first.kind.clone(),
        version: first.version,
        input: first.input.clone(),
        owner: None,
        background: false,
        abort_requested: true,
        abort_reason: None,
        abandon_on_restart: None,
        started_at: None,
        ended_at: None,
        state: TaskState::Terminal {
            outcome: TaskOutcome::Completed {
                result: json!({ "entryId": 99 }),
            },
        },
        memos: None,
    };
    commit(&storage, &[w_task(terminal.clone())]).await;
    assert_eq!(
        ok(storage.task(first_id, ctx()).await),
        Some(terminal.clone())
    );

    let pending = TaskQuery {
        status: Some(TaskStatus::Pending),
        ..Default::default()
    };
    let pending_page = ok(storage.scan_tasks(&pending, 1, None, ctx()).await);
    assert_eq!(ids!(pending_page.items), vec![second_id]);
    assert!(pending_page.next.is_some());
    let next_page = ok(storage
        .scan_tasks(&pending, 1, pending_page.next.as_ref(), ctx())
        .await);
    assert_eq!(ids!(next_page.items), vec![third_id]);
    let terminal_aborted = TaskQuery {
        status: Some(TaskStatus::Terminal),
        abort_requested: Some(true),
        ..Default::default()
    };
    assert_eq!(
        ok(storage.scan_tasks(&terminal_aborted, 10, None, ctx()).await).items,
        vec![terminal]
    );
    let background = TaskQuery {
        background: Some(true),
        ..Default::default()
    };
    let found = ok(storage.scan_tasks(&background, 10, None, ctx()).await);
    assert_eq!(ids!(found.items), vec![second_id]);
}

async fn stores_task_owners_and_statuses(storage: Store) {
    let root_id = create_root(&storage).await;
    let owner_id = mint::<TaskId>(&storage).await;
    let waiting_id = mint::<TaskId>(&storage).await;
    let completing_id = mint::<TaskId>(&storage).await;
    let owner = pending_task(owner_id, root_id);
    let waiting = TaskRecord {
        owner: Some(owner_id),
        state: TaskState::Waiting {
            checkpoint: json!({ "phase": "next" }),
            on: vec![owner_id],
            policy: JoinPolicy::AllSettled,
        },
        memos: Some(obj(json!({ "kept": true }))),
        ..pending_task(waiting_id, root_id)
    };
    let outcome = TaskOutcome::Failed {
        error: TaskOutcomeError {
            message: "held".to_owned(),
            detail: None,
        },
        result: None,
    };
    let completing = TaskRecord {
        owner: Some(owner_id),
        state: TaskState::Completing {
            outcome: outcome.clone(),
        },
        ..pending_task(completing_id, root_id)
    };
    commit(
        &storage,
        &[
            w_task(owner),
            w_task(waiting.clone()),
            w_task(completing.clone()),
        ],
    )
    .await;
    assert_eq!(
        ok(storage.task(waiting_id, ctx()).await),
        Some(waiting.clone())
    );
    assert_eq!(
        ok(storage.task(completing_id, ctx()).await),
        Some(completing.clone())
    );
    let scan = |status: TaskStatus| {
        let storage = storage.clone();
        async move {
            let query = TaskQuery {
                status: Some(status),
                ..Default::default()
            };
            ok(storage.scan_tasks(&query, 10, None, ctx()).await).items
        }
    };
    assert_eq!(scan(TaskStatus::Waiting).await, vec![waiting]);
    assert_eq!(scan(TaskStatus::Completing).await, vec![completing.clone()]);
    assert_eq!(ids!(scan(TaskStatus::Pending).await), vec![owner_id]);
    let terminal = TaskRecord {
        state: TaskState::Terminal { outcome },
        ..completing
    };
    commit(&storage, &[w_task(terminal.clone())]).await;
    assert_eq!(scan(TaskStatus::Completing).await, Vec::<TaskRecord>::new());
    assert_eq!(scan(TaskStatus::Terminal).await, vec![terminal]);
}

async fn indexes_request_ids(storage: Store) {
    let root_id = create_root(&storage).await;
    let second_conversation_id = mint::<ConversationId>(&storage).await;
    commit(
        &storage,
        &[w_conversation(conversation(second_conversation_id))],
    )
    .await;
    let first_id = mint::<SubmissionId>(&storage).await;
    let second_id = mint::<SubmissionId>(&storage).await;
    let other_conversation_id = mint::<SubmissionId>(&storage).await;
    let first = queued_input(first_id, root_id, Some("same"));
    let second = queued_input(second_id, root_id, Some("other"));
    let other_conversation =
        queued_input(other_conversation_id, second_conversation_id, Some("same"));
    commit(
        &storage,
        &[
            w_submission(first.clone()),
            w_submission(second.clone()),
            w_submission(other_conversation.clone()),
        ],
    )
    .await;
    assert_eq!(
        ok(storage.submission_by_request(root_id, "same", ctx()).await),
        Some(first)
    );
    assert_eq!(
        ok(storage
            .submission_by_request(second_conversation_id, "same", ctx())
            .await),
        Some(other_conversation)
    );

    let placed_entry = mint::<EntryId>(&storage).await;
    let placed_second = SubmissionRecord {
        status: SubmissionStatus::Placed,
        entry: Some(placed_entry),
        ..second
    };
    commit(&storage, &[w_submission(placed_second.clone())]).await;
    assert_eq!(
        ok(storage.submission(second_id, ctx()).await),
        Some(placed_second.clone())
    );
    assert_eq!(
        ok(storage.submission_by_request(root_id, "other", ctx()).await),
        Some(placed_second.clone())
    );

    let ids = |query: SubmissionQuery| {
        let storage = storage.clone();
        async move {
            let mut found = Vec::new();
            let mut cursor: Option<Cursor> = None;
            loop {
                let page = ok(storage
                    .scan_submissions(&query, 1, cursor.as_ref(), ctx())
                    .await);
                found.extend(ids!(page.items));
                cursor = page.next;
                if cursor.is_none() {
                    break;
                }
            }
            found
        }
    };
    assert_eq!(
        ids(SubmissionQuery::default()).await,
        vec![first_id, second_id, other_conversation_id]
    );
    assert_eq!(
        ids(SubmissionQuery {
            conversation_id: Some(root_id),
            ..Default::default()
        })
        .await,
        vec![first_id, second_id]
    );
    // A status change moves the record between status scans.
    assert_eq!(
        ids(SubmissionQuery {
            status: Some(SubmissionStatus::Queued),
            ..Default::default()
        })
        .await,
        vec![first_id, other_conversation_id]
    );
    assert_eq!(
        ids(SubmissionQuery {
            status: Some(SubmissionStatus::Placed),
            ..Default::default()
        })
        .await,
        vec![second_id]
    );
    assert_eq!(
        ids(SubmissionQuery {
            conversation_id: Some(second_conversation_id),
            status: Some(SubmissionStatus::Queued),
            order: None,
        })
        .await,
        vec![other_conversation_id]
    );
    assert_eq!(
        ids(SubmissionQuery {
            conversation_id: Some(second_conversation_id),
            status: Some(SubmissionStatus::Placed),
            order: None,
        })
        .await,
        Vec::<SubmissionId>::new()
    );
    let placed_query = SubmissionQuery {
        status: Some(SubmissionStatus::Placed),
        ..Default::default()
    };
    assert_eq!(
        ok(storage
            .scan_submissions(&placed_query, 10, None, ctx())
            .await)
        .items,
        vec![placed_second]
    );
}

async fn stores_passive_write_submissions(storage: Store) {
    let root_id = create_root(&storage).await;
    let done_id = mint::<SubmissionId>(&storage).await;
    let failed_id = mint::<SubmissionId>(&storage).await;
    let write = |id, request: &str| {
        submission(
            id,
            root_id,
            Some(request),
            SubmissionKind::Write,
            SubmissionStatus::Queued,
        )
    };
    let queued_done = write(done_id, "passive-done");
    let queued_failed = write(failed_id, "passive-failed");
    commit(
        &storage,
        &[
            w_submission(queued_done.clone()),
            w_submission(queued_failed.clone()),
        ],
    )
    .await;

    let done = SubmissionRecord {
        status: SubmissionStatus::Done,
        entry: Some(mint::<EntryId>(&storage).await),
        ..queued_done
    };
    let unanswered = SubmissionRecord {
        status: SubmissionStatus::Unanswered,
        reason: Some("closed".to_owned()),
        detail: Some(json!({ "retryable": false })),
        ..queued_failed
    };
    commit(
        &storage,
        &[w_submission(done.clone()), w_submission(unanswered.clone())],
    )
    .await;
    assert_eq!(
        ok(storage.submission(done_id, ctx()).await),
        Some(done.clone())
    );
    assert_eq!(
        ok(storage
            .submission_by_request(root_id, "passive-done", ctx())
            .await),
        Some(done)
    );
    assert_eq!(
        ok(storage.submission(failed_id, ctx()).await),
        Some(unanswered.clone())
    );
    assert_eq!(
        ok(storage
            .submission_by_request(root_id, "passive-failed", ctx())
            .await),
        Some(unanswered)
    );
}

async fn reconstructs_rewindable_documents(storage: Store) {
    let root_id = create_root(&storage).await;
    let first_id = mint::<DocumentId>(&storage).await;
    let first_record = rewindable(first_id, "conversation.notes", root_id);
    let initial = json!({ "items": ["a"], "nested": { "count": 1 } });
    let created_at = commit(
        &storage,
        &[w_create(first_record.clone(), base(1, initial.clone()))],
    )
    .await;
    let changed_at = commit(
        &storage,
        &[w_change(
            first_id,
            delta(
                1,
                json!([["p", ["items"], 1, 0, ["b"]], ["s", ["nested", "count"], 2]]),
            ),
        )],
    )
    .await;

    // The committed values are cloned: a later change of the caller's copy changes nothing.
    let mut caller_copy = initial.clone();
    caller_copy["items"]
        .as_array_mut()
        .expect("array")
        .push(json!("caller mutation"));
    let created = document(&storage, first_id, DocumentPoint::At(created_at))
        .await
        .expect("document");
    assert_eq!(created.version, 1);
    assert_eq!(
        Value::Object(created.value),
        json!({ "items": ["a"], "nested": { "count": 1 } })
    );
    assert_eq!(created.deltas_since_base, 0);
    let changed = document(&storage, first_id, DocumentPoint::At(changed_at))
        .await
        .expect("document");
    assert_eq!(
        Value::Object(changed.value.clone()),
        json!({ "items": ["a", "b"], "nested": { "count": 2 } })
    );
    assert_eq!(changed.deltas_since_base, 1);
    let mut read_value = changed.value;
    read_value["items"]
        .as_array_mut()
        .expect("array")
        .push(json!("read mutation"));
    assert_eq!(
        current_value(&storage, first_id).await.map(Value::Object),
        Some(json!({ "items": ["a", "b"], "nested": { "count": 2 } }))
    );

    let checkpoint_at = commit(
        &storage,
        &[w_change(
            first_id,
            base(
                2,
                json!({ "items": ["checkpoint"], "nested": { "count": 3 } }),
            ),
        )],
    )
    .await;
    let replaced_at = commit(
        &storage,
        &[w_change(
            first_id,
            delta(
                2,
                json!([["r", { "items": ["replacement"], "nested": { "count": 4 } }]]),
            ),
        )],
    )
    .await;
    let at_change = document(&storage, first_id, DocumentPoint::At(changed_at))
        .await
        .expect("document");
    assert_eq!(at_change.version, 1);
    assert_eq!(
        Value::Object(at_change.value),
        json!({ "items": ["a", "b"], "nested": { "count": 2 } })
    );
    let at_checkpoint = document(&storage, first_id, DocumentPoint::At(checkpoint_at))
        .await
        .expect("document");
    assert_eq!(at_checkpoint.version, 2);
    assert_eq!(
        Value::Object(at_checkpoint.value),
        json!({ "items": ["checkpoint"], "nested": { "count": 3 } })
    );
    assert_eq!(at_checkpoint.deltas_since_base, 0);
    let at_replaced = document(&storage, first_id, DocumentPoint::At(replaced_at))
        .await
        .expect("document");
    assert_eq!(
        Value::Object(at_replaced.value),
        json!({ "items": ["replacement"], "nested": { "count": 4 } })
    );
    assert_eq!(at_replaced.deltas_since_base, 1);
    assert_eq!(
        document(&storage, first_id, DocumentPoint::Current)
            .await
            .map(|stored| stored.deltas_since_base),
        Some(1)
    );

    let second_id = mint::<DocumentId>(&storage).await;
    let retired_at = commit(
        &storage,
        &[
            w_create(
                DocumentCreate {
                    id: second_id,
                    ..first_record.clone()
                },
                base(1, json!({ "items": ["new"] })),
            ),
            w_retire(first_id),
            w_change(first_id, delta(2, json!([["s", ["retiring"], true]]))),
        ],
    )
    .await;
    let scope = first_record.scope;
    let notes = address(&first_record.kind, scope, None);
    assert_eq!(
        find_document(&storage, &notes, DocumentPoint::At(changed_at))
            .await
            .map(|record| record.id),
        Some(first_id)
    );
    let replacement = find_document(&storage, &notes, DocumentPoint::At(retired_at))
        .await
        .expect("record");
    assert_eq!(replacement.id, second_id);
    assert_eq!(replacement.created_at, retired_at);
    assert_eq!(
        scan_document_ids(&storage, scope, DocumentPoint::At(changed_at), None).await,
        vec![first_id]
    );
    assert_eq!(
        scan_document_ids(&storage, scope, DocumentPoint::At(retired_at), None).await,
        vec![second_id]
    );
    assert!(document(&storage, first_id, DocumentPoint::At(retired_at))
        .await
        .is_none());
    assert_eq!(
        current_value(&storage, second_id).await.map(Value::Object),
        Some(json!({ "items": ["new"] }))
    );
}

fn row_value(value: i64, stable: String) -> Value {
    json!({ "value": value, "stable": stable })
}

fn set_row_ops(index: usize, revision: i64) -> Value {
    json!([
        ["s", ["rows", index, "value"], -revision],
        ["s", ["revision"], revision]
    ])
}

fn apply_row_change(document: &mut Value, index: usize, revision: i64) {
    document["rows"][index]["value"] = json!(-revision);
    document["revision"] = json!(revision);
}

async fn streams_long_document_tails(storage: Store) {
    let root_id = create_root(&storage).await;
    let id = mint::<DocumentId>(&storage).await;
    let record = rewindable(id, "conversation.long-tail", root_id);
    let rows = |offset: i64, prefix: &str| -> Vec<Value> {
        (0..512)
            .map(|value| row_value(offset + value, format!("{prefix}-{value}")))
            .collect()
    };
    let initial = json!({ "revision": 0, "rows": rows(0, "row") });
    let created_at = commit(&storage, &[w_create(record, base(1, initial.clone()))]).await;
    let mut before_replacement = initial.clone();
    let mut before_replacement_at = created_at;
    for revision in 1..=24_i64 {
        let index = (revision as usize * 17) % 512;
        apply_row_change(&mut before_replacement, index, revision);
        before_replacement_at = commit(
            &storage,
            &[w_change(id, delta(1, set_row_ops(index, revision)))],
        )
        .await;
    }

    let mut replacement = json!({ "revision": 100, "rows": rows(10_000, "new") });
    let replacement_snapshot = replacement.clone();
    let replacement_at = commit(
        &storage,
        &[w_change(id, delta(1, json!([["r", replacement.clone()]])))],
    )
    .await;
    replacement["rows"][0]["value"] = json!(-999);

    let mut current = replacement_snapshot.clone();
    for revision in 101..=124_i64 {
        let index = (revision as usize * 19) % 512;
        apply_row_change(&mut current, index, revision);
        commit(
            &storage,
            &[w_change(id, delta(1, set_row_ops(index, revision)))],
        )
        .await;
    }

    let value_at = |at: DocumentPoint| {
        let storage = storage.clone();
        async move {
            document(&storage, id, at)
                .await
                .map(|stored| Value::Object(stored.value))
        }
    };
    assert_eq!(value_at(DocumentPoint::At(created_at)).await, Some(initial));
    assert_eq!(
        value_at(DocumentPoint::At(before_replacement_at)).await,
        Some(before_replacement)
    );
    assert_eq!(
        value_at(DocumentPoint::At(replacement_at)).await,
        Some(replacement_snapshot)
    );
    let mut read = document(&storage, id, DocumentPoint::Current)
        .await
        .expect("document")
        .value;
    assert_eq!(Value::Object(read.clone()), current);
    read["rows"][0]["value"] = json!(-1_000);
    assert_eq!(value_at(DocumentPoint::Current).await, Some(current));
}

async fn copies_document_bases(storage: Store) {
    let root_id = create_root(&storage).await;
    let child_id = mint::<ConversationId>(&storage).await;
    let second_child_id = mint::<ConversationId>(&storage).await;
    commit(
        &storage,
        &[
            w_conversation(conversation(child_id)),
            w_conversation(conversation(second_child_id)),
        ],
    )
    .await;
    let source_id = mint::<DocumentId>(&storage).await;
    let source_record = rewindable(source_id, "copy.source", root_id);
    let created_at = commit(
        &storage,
        &[w_create(
            source_record.clone(),
            base(2, json!({ "count": 1, "rows": [{ "value": "base" }] })),
        )],
    )
    .await;
    commit(
        &storage,
        &[w_change(
            source_id,
            delta(
                2,
                json!([["s", ["count"], 2], ["p", ["rows"], 1, 0, [{ "value": "current" }]]]),
            ),
        )],
    )
    .await;
    let historical_copy_id = mint::<DocumentId>(&storage).await;
    let current_copy_id = mint::<DocumentId>(&storage).await;
    let retired_copy_id = mint::<DocumentId>(&storage).await;
    let child_record = |id, conversation_id| DocumentCreate {
        id,
        scope: DocumentScope::Conversation { conversation_id },
        ..source_record.clone()
    };
    commit(
        &storage,
        &[
            w_copy(
                child_record(historical_copy_id, child_id),
                source_id,
                DocumentPoint::At(created_at),
            ),
            w_copy(
                child_record(current_copy_id, second_child_id),
                source_id,
                DocumentPoint::Current,
            ),
            w_copy(
                child_record(retired_copy_id, root_id),
                source_id,
                DocumentPoint::Current,
            ),
            w_retire(retired_copy_id),
        ],
    )
    .await;
    let historical = document(&storage, historical_copy_id, DocumentPoint::Current)
        .await
        .expect("copy");
    assert_eq!(historical.version, 2);
    assert_eq!(
        Value::Object(historical.value),
        json!({ "count": 1, "rows": [{ "value": "base" }] })
    );
    let current = document(&storage, current_copy_id, DocumentPoint::Current)
        .await
        .expect("copy");
    assert_eq!(current.version, 2);
    let copied_current =
        json!({ "count": 2, "rows": [{ "value": "base" }, { "value": "current" }] });
    assert_eq!(Value::Object(current.value), copied_current);
    assert!(document(&storage, retired_copy_id, DocumentPoint::Current)
        .await
        .is_none());

    commit(
        &storage,
        &[
            w_change(source_id, base(2, json!({ "count": 99, "rows": [] }))),
            w_retire(source_id),
        ],
    )
    .await;
    assert_eq!(
        current_value(&storage, current_copy_id)
            .await
            .map(Value::Object),
        Some(copied_current.clone())
    );

    let latest_source_id = mint::<DocumentId>(&storage).await;
    let latest_copy_id = mint::<DocumentId>(&storage).await;
    let latest_source = doc_create(
        latest_source_id,
        "copy.latest",
        DocumentScope::Conversation {
            conversation_id: root_id,
        },
        None,
        Some((HistoryPolicy::Latest, ForkPolicy::Current)),
    );
    commit(
        &storage,
        &[w_create(
            latest_source.clone(),
            base(4, json!({ "retained": "copy" })),
        )],
    )
    .await;
    commit(
        &storage,
        &[w_copy(
            DocumentCreate {
                id: latest_copy_id,
                scope: DocumentScope::Conversation {
                    conversation_id: child_id,
                },
                ..latest_source
            },
            latest_source_id,
            DocumentPoint::Current,
        )],
    )
    .await;
    commit(
        &storage,
        &[
            w_change(
                latest_source_id,
                base(4, json!({ "retained": "source-only" })),
            ),
            w_retire(latest_source_id),
        ],
    )
    .await;
    let latest_copy = document(&storage, latest_copy_id, DocumentPoint::Current)
        .await
        .expect("copy");
    assert_eq!(latest_copy.version, 4);
    assert_eq!(
        Value::Object(latest_copy.value),
        json!({ "retained": "copy" })
    );

    // Copying a source that the same batch retires is ambiguous and rejected without effect.
    let conflict_id = mint::<DocumentId>(&storage).await;
    let conflict = storage
        .commit(
            &[
                w_copy(
                    child_record(conflict_id, child_id),
                    current_copy_id,
                    DocumentPoint::Current,
                ),
                w_retire(current_copy_id),
            ],
            ctx(),
        )
        .await;
    // Rejected without effect: the copy and the retirement in the same batch are both absent.
    assert!(conflict.is_err());
    assert!(document(&storage, conflict_id, DocumentPoint::Current)
        .await
        .is_none());
    assert_eq!(
        current_value(&storage, current_copy_id)
            .await
            .map(Value::Object),
        Some(copied_current)
    );

    let mismatch_id = mint::<DocumentId>(&storage).await;
    let mismatch = storage
        .commit(
            &[w_copy(
                DocumentCreate {
                    kind: "copy.mismatch".to_owned(),
                    ..child_record(mismatch_id, child_id)
                },
                current_copy_id,
                DocumentPoint::Current,
            )],
            ctx(),
        )
        .await;
    assert!(mismatch.is_err());
    assert!(document(&storage, mismatch_id, DocumentPoint::Current)
        .await
        .is_none());
}

async fn uses_bases_for_version_transitions(storage: Store) {
    create_root(&storage).await;
    let id = mint::<DocumentId>(&storage).await;
    let record = doc_create(id, "session.settings", DocumentScope::Session, None, None);
    commit(
        &storage,
        &[w_create(record, base(1, json!({ "count": 1 })))],
    )
    .await;
    commit(
        &storage,
        &[w_change(id, delta(1, json!([["s", ["count"], 2]])))],
    )
    .await;
    let migrated_at = commit(&storage, &[w_change(id, base(2, json!({ "count": 3 })))]).await;
    let current = document(&storage, id, DocumentPoint::Current)
        .await
        .expect("document");
    assert_eq!(current.version, 2);
    assert_eq!(Value::Object(current.value), json!({ "count": 3 }));
    expect_err_contains(
        storage
            .document(id, DocumentPoint::At(migrated_at), ctx())
            .await,
        "does not retain historical content",
    );

    expect_err_contains(
        storage
            .commit(
                &[w_change(id, delta(1, json!([["s", ["count"], 4]])))],
                ctx(),
            )
            .await,
        "version transition requires a base",
    );
    assert_eq!(
        current_value(&storage, id).await.map(Value::Object),
        Some(json!({ "count": 3 }))
    );
    commit(&storage, &[w_retire(id)]).await;
    assert!(document(&storage, id, DocumentPoint::Current)
        .await
        .is_none());
}

async fn indexes_logical_addresses(storage: Store) {
    let root_id = create_root(&storage).await;
    let first_id = mint::<DocumentId>(&storage).await;
    let second_id = mint::<DocumentId>(&storage).await;
    let conversation_doc_id = mint::<DocumentId>(&storage).await;
    let task_id = mint::<TaskId>(&storage).await;
    let task_singleton_id = mint::<DocumentId>(&storage).await;
    let task_family_id = mint::<DocumentId>(&storage).await;
    let task_other_kind_id = mint::<DocumentId>(&storage).await;
    let session = DocumentScope::Session;
    let conversation_scope = DocumentScope::Conversation {
        conversation_id: root_id,
    };
    let task_scope = DocumentScope::Task { task_id };
    let created_at = commit(
        &storage,
        &[
            w_task(pending_task(task_id, root_id)),
            w_create(
                doc_create(first_id, "cache", session, Some("__proto__"), None),
                base(1, json!({ "owner": "first" })),
            ),
            w_create(
                doc_create(second_id, "cache", session, Some("constructor"), None),
                base(1, json!({ "owner": "second" })),
            ),
            w_create(
                doc_create(
                    conversation_doc_id,
                    "cache",
                    conversation_scope,
                    Some("__proto__"),
                    Some((HistoryPolicy::Latest, ForkPolicy::Current)),
                ),
                base(1, json!({ "owner": "conversation" })),
            ),
            w_create(
                doc_create(task_singleton_id, "task.cache", task_scope, None, None),
                base(1, json!({ "owner": "singleton" })),
            ),
            w_create(
                doc_create(
                    task_family_id,
                    "task.cache",
                    task_scope,
                    Some("member"),
                    None,
                ),
                base(1, json!({ "owner": "family" })),
            ),
            w_create(
                doc_create(task_other_kind_id, "task.other", task_scope, None, None),
                base(1, json!({ "owner": "other" })),
            ),
        ],
    )
    .await;

    assert_eq!(
        find_document(
            &storage,
            &address("cache", session, Some("__proto__")),
            DocumentPoint::Current
        )
        .await
        .map(|record| record.id),
        Some(first_id)
    );
    let session_query = DocumentQuery {
        scope: session,
        at: DocumentPoint::Current,
        kind: None,
    };
    assert_eq!(
        ok(storage.scan_documents(&session_query, 1, None, ctx()).await)
            .items
            .len(),
        1
    );
    let first = ok(storage.scan_documents(&session_query, 1, None, ctx()).await);
    let second = ok(storage
        .scan_documents(&session_query, 1, first.next.as_ref(), ctx())
        .await);
    let mut found = ids!(first.items);
    found.extend(ids!(second.items));
    assert_eq!(found, vec![first_id, second_id]);
    assert_eq!(
        scan_document_ids(&storage, conversation_scope, DocumentPoint::Current, None).await,
        vec![conversation_doc_id]
    );
    assert_eq!(
        find_document(
            &storage,
            &address("task.cache", task_scope, None),
            DocumentPoint::Current
        )
        .await
        .map(|record| record.id),
        Some(task_singleton_id)
    );
    assert_eq!(
        find_document(
            &storage,
            &address("task.cache", task_scope, Some("member")),
            DocumentPoint::Current
        )
        .await
        .map(|record| record.id),
        Some(task_family_id)
    );
    assert_eq!(
        scan_document_ids(
            &storage,
            task_scope,
            DocumentPoint::Current,
            Some("task.cache")
        )
        .await,
        vec![task_singleton_id, task_family_id]
    );
    expect_err_contains(
        storage
            .document(task_singleton_id, DocumentPoint::At(created_at), ctx())
            .await,
        "does not retain historical content",
    );
}

async fn keeps_document_lifecycle_atomic(storage: Store) {
    let root_id = create_root(&storage).await;
    let first_id = mint::<DocumentId>(&storage).await;
    let second_id = mint::<DocumentId>(&storage).await;
    let record = doc_create(first_id, "singleton", DocumentScope::Session, None, None);
    commit(
        &storage,
        &[w_create(record.clone(), base(1, json!({ "value": 1 })))],
    )
    .await;
    expect_err_contains(
        storage
            .commit(
                &[
                    w_create(
                        DocumentCreate {
                            id: second_id,
                            ..record.clone()
                        },
                        base(1, json!({ "value": 2 })),
                    ),
                    w_change(first_id, delta(1, json!([]))),
                ],
                ctx(),
            )
            .await,
        "already has a current incarnation",
    );
    assert_eq!(
        current_value(&storage, first_id).await.map(Value::Object),
        Some(json!({ "value": 1 }))
    );
    assert!(document(&storage, second_id, DocumentPoint::Current)
        .await
        .is_none());

    let empty_id = mint::<DocumentId>(&storage).await;
    let conversation_scope = DocumentScope::Conversation {
        conversation_id: root_id,
    };
    let empty_at = commit(
        &storage,
        &[
            w_create(
                doc_create(
                    empty_id,
                    &record.kind,
                    conversation_scope,
                    Some("empty"),
                    Some((HistoryPolicy::Rewindable, ForkPolicy::Initial)),
                ),
                base(1, json!({})),
            ),
            w_retire(empty_id),
        ],
    )
    .await;
    assert!(document(&storage, empty_id, DocumentPoint::Current)
        .await
        .is_none());
    assert!(document(&storage, empty_id, DocumentPoint::At(empty_at))
        .await
        .is_none());
    assert!(find_document(
        &storage,
        &address(&record.kind, conversation_scope, Some("empty")),
        DocumentPoint::At(empty_at)
    )
    .await
    .is_none());
}

async fn rolls_back_tables_and_indexes(storage: Store) {
    let root_id = create_root(&storage).await;
    let task_id = mint::<TaskId>(&storage).await;
    let submission_id = mint::<SubmissionId>(&storage).await;
    let document_id = mint::<DocumentId>(&storage).await;
    let task = pending_task(task_id, root_id);
    let queued = queued_input(submission_id, root_id, Some("atomic"));
    let record = doc_create(document_id, "atomic", DocumentScope::Session, None, None);
    let baseline_seq = commit(
        &storage,
        &[
            w_task(task.clone()),
            w_submission(queued.clone()),
            w_create(record.clone(), base(1, json!({ "count": 1 }))),
        ],
    )
    .await;

    let entry_id = mint::<EntryId>(&storage).await;
    let conflicting_document_id = mint::<DocumentId>(&storage).await;
    expect_err_contains(
        storage
            .commit(
                &[
                    w_task(TaskRecord {
                        state: TaskState::Running {
                            checkpoint: json!({ "phase": "effect" }),
                        },
                        ..task.clone()
                    }),
                    w_submission(SubmissionRecord {
                        status: SubmissionStatus::Unanswered,
                        reason: Some("failed".to_owned()),
                        ..queued.clone()
                    }),
                    w_entry(entry_of_kind(entry_id, root_id, "transient")),
                    w_create(
                        DocumentCreate {
                            id: conflicting_document_id,
                            ..record.clone()
                        },
                        base(1, json!({ "count": 2 })),
                    ),
                ],
                ctx(),
            )
            .await,
        "already has a current incarnation",
    );

    assert_eq!(ok(storage.task(task_id, ctx()).await), Some(task.clone()));
    let pending = TaskQuery {
        status: Some(TaskStatus::Pending),
        ..Default::default()
    };
    assert_eq!(
        ok(storage.scan_tasks(&pending, 10, None, ctx()).await).items,
        vec![task]
    );
    assert_eq!(
        ok(storage
            .submission_by_request(root_id, "atomic", ctx())
            .await),
        Some(queued)
    );
    assert!(ok(storage.entry(entry_id, ctx()).await).is_none());
    assert!(
        document(&storage, conflicting_document_id, DocumentPoint::Current)
            .await
            .is_none()
    );
    assert_eq!(
        find_document(
            &storage,
            &address(&record.kind, record.scope, None),
            DocumentPoint::Current
        )
        .await
        .map(|found| found.id),
        Some(document_id)
    );
    let after_rollback_seq = commit(
        &storage,
        &[w_change(
            document_id,
            delta(1, json!([["s", ["count"], 3]])),
        )],
    )
    .await;
    assert!(after_rollback_seq > baseline_seq);
}

// TS uses the lone surrogates U+D800 and U+D801, which a lossy encoding maps to the same replacement
// character. Rust strings cannot hold them, so the case uses U+FFFD and U+FFFE instead.
async fn keeps_string_identities_lossless(storage: Store) {
    let root_id = create_root(&storage).await;
    let first = "\u{fffd}";
    let second = "\u{fffe}";
    let first_task_id = mint::<TaskId>(&storage).await;
    let second_task_id = mint::<TaskId>(&storage).await;
    let first_submission_id = mint::<SubmissionId>(&storage).await;
    let second_submission_id = mint::<SubmissionId>(&storage).await;
    let first_kind_document_id = mint::<DocumentId>(&storage).await;
    let second_kind_document_id = mint::<DocumentId>(&storage).await;
    let first_key_document_id = mint::<DocumentId>(&storage).await;
    let second_key_document_id = mint::<DocumentId>(&storage).await;
    let session = DocumentScope::Session;
    commit(
        &storage,
        &[
            w_task(TaskRecord {
                kind: first.to_owned(),
                ..pending_task(first_task_id, root_id)
            }),
            w_task(TaskRecord {
                kind: second.to_owned(),
                ..pending_task(second_task_id, root_id)
            }),
            w_submission(queued_input(first_submission_id, root_id, Some(first))),
            w_submission(queued_input(second_submission_id, root_id, Some(second))),
            w_create(
                doc_create(first_kind_document_id, first, session, None, None),
                base(1, json!({ "identity": "first kind" })),
            ),
            w_create(
                doc_create(second_kind_document_id, second, session, None, None),
                base(1, json!({ "identity": "second kind" })),
            ),
            w_create(
                doc_create(first_key_document_id, "family", session, Some(first), None),
                base(1, json!({ "identity": "first key" })),
            ),
            w_create(
                doc_create(
                    second_key_document_id,
                    "family",
                    session,
                    Some(second),
                    None,
                ),
                base(1, json!({ "identity": "second key" })),
            ),
        ],
    )
    .await;

    let by_kind = |kind: &str| TaskQuery {
        kind: Some(kind.to_owned()),
        ..Default::default()
    };
    let found = ok(storage.scan_tasks(&by_kind(first), 10, None, ctx()).await);
    assert_eq!(ids!(found.items), vec![first_task_id]);
    let found = ok(storage.scan_tasks(&by_kind(second), 10, None, ctx()).await);
    assert_eq!(ids!(found.items), vec![second_task_id]);
    assert_eq!(
        ok(storage.task(first_task_id, ctx()).await).map(|task| task.kind),
        Some(first.to_owned())
    );
    assert_eq!(
        ok(storage.task(second_task_id, ctx()).await).map(|task| task.kind),
        Some(second.to_owned())
    );
    let by_request =
        ok(storage.submission_by_request(root_id, first, ctx()).await).expect("submission");
    assert_eq!(by_request.request_id.as_deref(), Some(first));
    assert_eq!(by_request.id, first_submission_id);
    assert_eq!(
        ok(storage.submission_by_request(root_id, second, ctx()).await).map(|found| found.id),
        Some(second_submission_id)
    );
    let find_id = |kind: &str, key: Option<&str>| {
        let storage = storage.clone();
        let address = address(kind, session, key);
        async move {
            find_document(&storage, &address, DocumentPoint::Current)
                .await
                .map(|record| record.id)
        }
    };
    assert_eq!(find_id(first, None).await, Some(first_kind_document_id));
    assert_eq!(find_id(second, None).await, Some(second_kind_document_id));
    assert_eq!(
        find_id("family", Some(first)).await,
        Some(first_key_document_id)
    );
    assert_eq!(
        find_id("family", Some(second)).await,
        Some(second_key_document_id)
    );
    assert_eq!(
        scan_document_ids(&storage, session, DocumentPoint::Current, Some(first)).await,
        vec![first_kind_document_id]
    );
}

async fn keeps_global_id_namespace(storage: Store) {
    let root_id = create_root(&storage).await;
    let explicit_entry_id = EntryId(100);
    commit(&storage, &[w_entry(entry(explicit_entry_id, root_id))]).await;
    assert_eq!(mint::<EntryId>(&storage).await, EntryId(101));
    expect_err_contains(
        storage
            .commit(
                &[w_task(pending_task(TaskId(explicit_entry_id.0), root_id))],
                ctx(),
            )
            .await,
        &format!("ID {explicit_entry_id} already belongs to entry"),
    );

    commit(
        &storage,
        &[w_entry(entry_of_kind(
            EntryId(MAX_SAFE_INTEGER),
            root_id,
            "last-id",
        ))],
    )
    .await;
    expect_err_contains(storage.mint_id().await, "ID space is exhausted");
    expect_err_contains(storage.mint_id().await, "ID space is exhausted");
}

async fn rejects_after_close(storage: Store) {
    create_root(&storage).await;
    ok(storage.close(ctx()).await);
    expect_err_contains(
        storage.conversation(ROOT_CONVERSATION_ID, ctx()).await,
        "closed",
    );
    expect_err_contains(storage.commit(&[], ctx()).await, "closed");
    expect_err_contains(storage.mint_id().await, "closed");
}
