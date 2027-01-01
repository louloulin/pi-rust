//! Port of `test/sqlite-storage.test.ts` and the storage-relevant cases of `test/sqlite-facade.test.ts`,
//! plus the shared storage conformance suite over `SqliteStorage`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use pi_chord::context::{background_context, Context};
use pi_chord::delta::ops_from_json;
use pi_durable::error::{Error, Result};
use pi_durable::ids::{ConversationId, DocumentId, EntryId, Seq, SubmissionId, TaskId};
use pi_durable::storage::sqlite::{open_sqlite_storage, NodeSqliteStorageOptions, SqliteStorage};
use pi_durable::testing::{run_storage_conformance, StorageProvider, UseStorage};
use pi_durable::types::{
    mint, ConversationQuery, ConversationRecord, Cursor, DocumentAddress, DocumentContent,
    DocumentCreate, DocumentPoint, DocumentQuery, DocumentRecord, EntryQuery, EntryRecord, Page,
    Storage, StorageWrite, StoredDocument, StoredEntry, SubmissionQuery, SubmissionRecord,
    TaskQuery, TaskRecord, ROOT_CONVERSATION_ID,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

fn context() -> &'static Context {
    background_context()
}

fn options() -> NodeSqliteStorageOptions {
    NodeSqliteStorageOptions::default()
}

fn db_path(directory: &tempfile::TempDir) -> PathBuf {
    directory.path().join("storage.sqlite")
}

fn read_only(path: &Path) -> Connection {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).expect("open read-only")
}

fn scalar(connection: &Connection, sql: &str) -> i64 {
    connection
        .query_row(sql, [], |row| row.get(0))
        .expect("scalar")
}

fn entry(id: u64, conversation_id: ConversationId, data: Option<Value>) -> EntryRecord {
    let mut value = json!({ "id": id, "conversationId": conversation_id.0, "kind": "message" });
    if let Some(data) = data {
        value["data"] = data;
    }
    serde_json::from_value(value).expect("entry record")
}

fn entry_write(id: u64, data: Option<Value>) -> StorageWrite {
    StorageWrite::Entry {
        value: entry(id, ROOT_CONVERSATION_ID, data),
    }
}

async fn create_root(storage: &dyn Storage) -> Seq {
    storage
        .commit(
            &[StorageWrite::Conversation {
                value: ConversationRecord {
                    id: ROOT_CONVERSATION_ID,
                    parent: None,
                    owner: None,
                },
            }],
            context(),
        )
        .await
        .expect("create root")
}

fn pending_task(id: u64) -> TaskRecord {
    serde_json::from_value(json!({
        "id": id,
        "conversationId": 1,
        "kind": "test.task",
        "version": 1,
        "input": null,
        "state": { "status": "pending", "checkpoint": { "phase": "ready" } },
        "background": false,
        "abortRequested": false,
    }))
    .expect("task record")
}

fn session_document(id: u64, kind: &str) -> DocumentCreate {
    serde_json::from_value(json!({ "id": id, "kind": kind, "scope": { "kind": "session" } }))
        .expect("create")
}

fn base(version: u32, value: Value) -> DocumentContent {
    let Value::Object(value) = value else {
        panic!("base value must be an object")
    };
    DocumentContent::Base { version, value }
}

fn delta(version: u32, ops: Value) -> DocumentContent {
    DocumentContent::Delta {
        version,
        ops: ops_from_json(&ops).expect("ops"),
    }
}

fn create_document(id: u64, kind: &str, content: DocumentContent) -> StorageWrite {
    StorageWrite::DocumentCreate {
        record: session_document(id, kind),
        content,
    }
}

fn change_document(id: u64, content: DocumentContent) -> StorageWrite {
    StorageWrite::DocumentChange {
        id: DocumentId(id),
        content,
    }
}

async fn commit(storage: &dyn Storage, writes: Vec<StorageWrite>) -> Seq {
    storage.commit(&writes, context()).await.expect("commit")
}

async fn open(path: &Path) -> SqliteStorage {
    open_sqlite_storage(path, options())
        .await
        .expect("open storage")
}

fn error_text(result: Result<impl std::fmt::Debug>) -> String {
    format!("{}", result.expect_err("expected an error"))
}

// ─── shared conformance ───────────────────────────────────────────────────────────────────────

struct SqliteProvider;

#[async_trait]
impl StorageProvider for SqliteProvider {
    async fn with_storage(&self, use_storage: UseStorage) {
        let directory = tempfile::tempdir().expect("tempdir");
        let storage = Arc::new(open(&db_path(&directory)).await);
        use_storage(storage.clone()).await;
        storage.close(context()).await.expect("close");
    }
}

// registerStorageConformance(..., "SqliteStorage", ...)
#[tokio::test(flavor = "multi_thread")]
async fn sqlite_storage_conforms() {
    run_storage_conformance(&SqliteProvider).await;
}

/// Closes and reopens the database after every commit, so each case also exercises persistence.
struct ReopeningStorage {
    current: Mutex<Arc<SqliteStorage>>,
    path: PathBuf,
    closed: Mutex<bool>,
}

impl ReopeningStorage {
    fn current(&self) -> Arc<SqliteStorage> {
        self.current.lock().clone()
    }
}

#[async_trait]
impl Storage for ReopeningStorage {
    async fn commit(&self, writes: &[StorageWrite], commit_context: &Context) -> Result<Seq> {
        let current = self.current();
        let result = current.commit(writes, commit_context).await;
        if *self.closed.lock() {
            return result;
        }
        current.close(context()).await?;
        *self.current.lock() = Arc::new(open(&self.path).await);
        result
    }

    async fn mint_id(&self) -> Result<u64> {
        self.current().mint_id().await
    }

    async fn conversation(
        &self,
        id: ConversationId,
        c: &Context,
    ) -> Result<Option<ConversationRecord>> {
        self.current().conversation(id, c).await
    }

    async fn scan_conversations(
        &self,
        query: &ConversationQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        c: &Context,
    ) -> Result<Page<ConversationRecord>> {
        self.current()
            .scan_conversations(query, limit, cursor, c)
            .await
    }

    async fn entry(&self, id: EntryId, c: &Context) -> Result<Option<StoredEntry>> {
        self.current().entry(id, c).await
    }

    async fn visible_entry(
        &self,
        conversation_id: ConversationId,
        id: EntryId,
        c: &Context,
    ) -> Result<Option<StoredEntry>> {
        self.current().visible_entry(conversation_id, id, c).await
    }

    async fn find_latest_head_marker(
        &self,
        conversation_id: ConversationId,
        at_or_before_entry_id: Option<EntryId>,
        c: &Context,
    ) -> Result<Option<EntryRecord>> {
        self.current()
            .find_latest_head_marker(conversation_id, at_or_before_entry_id, c)
            .await
    }

    async fn scan_entries(
        &self,
        query: &EntryQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        c: &Context,
    ) -> Result<Page<EntryRecord>> {
        self.current().scan_entries(query, limit, cursor, c).await
    }

    async fn task(&self, id: TaskId, c: &Context) -> Result<Option<TaskRecord>> {
        self.current().task(id, c).await
    }

    async fn scan_tasks(
        &self,
        query: &TaskQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        c: &Context,
    ) -> Result<Page<TaskRecord>> {
        self.current().scan_tasks(query, limit, cursor, c).await
    }

    async fn submission(&self, id: SubmissionId, c: &Context) -> Result<Option<SubmissionRecord>> {
        self.current().submission(id, c).await
    }

    async fn scan_submissions(
        &self,
        query: &SubmissionQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        c: &Context,
    ) -> Result<Page<SubmissionRecord>> {
        self.current()
            .scan_submissions(query, limit, cursor, c)
            .await
    }

    async fn submission_by_request(
        &self,
        conversation_id: ConversationId,
        request_id: &str,
        c: &Context,
    ) -> Result<Option<SubmissionRecord>> {
        self.current()
            .submission_by_request(conversation_id, request_id, c)
            .await
    }

    async fn find_document(
        &self,
        address: &DocumentAddress,
        at: DocumentPoint,
        c: &Context,
    ) -> Result<Option<DocumentRecord>> {
        self.current().find_document(address, at, c).await
    }

    async fn document(
        &self,
        id: DocumentId,
        at: DocumentPoint,
        c: &Context,
    ) -> Result<Option<StoredDocument>> {
        self.current().document(id, at, c).await
    }

    async fn scan_documents(
        &self,
        query: &DocumentQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        c: &Context,
    ) -> Result<Page<DocumentRecord>> {
        self.current().scan_documents(query, limit, cursor, c).await
    }

    async fn close(&self, c: &Context) -> Result<()> {
        {
            let mut closed = self.closed.lock();
            if *closed {
                return Ok(());
            }
            *closed = true;
        }
        self.current().close(c).await
    }
}

struct ReopeningProvider;

#[async_trait]
impl StorageProvider for ReopeningProvider {
    async fn with_storage(&self, use_storage: UseStorage) {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = db_path(&directory);
        open(&path).await.close(context()).await.expect("close");
        let storage = Arc::new(ReopeningStorage {
            current: Mutex::new(Arc::new(open(&path).await)),
            path,
            closed: Mutex::new(false),
        });
        use_storage(storage.clone()).await;
        storage.close(context()).await.expect("close");
    }
}

// registerStorageConformance(..., "SqliteStorage across reopen", ...)
#[tokio::test(flavor = "multi_thread")]
async fn sqlite_storage_across_reopen_conforms() {
    run_storage_conformance(&ReopeningProvider).await;
}

// ─── sqlite-storage.test.ts ───────────────────────────────────────────────────────────────────

// "persists records, sequence allocation, and global ID allocation across reopen"
#[tokio::test]
async fn persists_records_sequence_allocation_and_global_id_allocation_across_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = db_path(&directory);
    let storage = open(&path).await;
    assert_eq!(create_root(&storage).await, Seq(1));
    let entry_id: EntryId = mint(&storage).await.unwrap();
    assert_eq!(
        commit(&storage, vec![entry_write(entry_id.0, None)]).await,
        Seq(2)
    );
    storage.close(context()).await.unwrap();

    let reopened = open(&path).await;
    assert_eq!(
        reopened.entry(entry_id, context()).await.unwrap(),
        Some(StoredEntry {
            entry: entry(entry_id.0, ROOT_CONVERSATION_ID, None),
            commit_seq: Seq(2),
        })
    );
    assert_eq!(
        mint::<EntryId>(&reopened).await.unwrap(),
        EntryId(entry_id.0 + 1)
    );
    let task_id = reopened.mint_id().await.unwrap();
    assert_eq!(
        commit(
            &reopened,
            vec![StorageWrite::Task {
                value: pending_task(task_id)
            }]
        )
        .await,
        Seq(3)
    );
    reopened.close(context()).await.unwrap();
}

// "namespaces tables and indexes with a prefix across reopen"
#[tokio::test]
async fn namespaces_tables_and_indexes_with_a_prefix_across_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = db_path(&directory);
    {
        let host = Connection::open(&path).unwrap();
        host.execute_batch("CREATE TABLE tasks (text TEXT)")
            .unwrap();
    }
    let prefixed = || NodeSqliteStorageOptions {
        prefix: Some("pi_".to_owned()),
        ..options()
    };
    let storage = open_sqlite_storage(&path, prefixed()).await.unwrap();
    assert_eq!(create_root(&storage).await, Seq(1));
    storage.close(context()).await.unwrap();

    let reopened = open_sqlite_storage(&path, prefixed()).await.unwrap();
    assert_eq!(
        reopened
            .conversation(ROOT_CONVERSATION_ID, context())
            .await
            .unwrap(),
        Some(ConversationRecord {
            id: ROOT_CONVERSATION_ID,
            parent: None,
            owner: None
        })
    );
    let database = Connection::open(&path).unwrap();
    let mut statement = database
        .prepare("SELECT name FROM sqlite_master WHERE type IN ('table', 'index') AND name NOT LIKE 'sqlite_%'")
        .unwrap();
    let names: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    let unprefixed: Vec<&String> = names
        .iter()
        .filter(|name| !name.starts_with("pi_"))
        .collect();
    assert_eq!(unprefixed, vec!["tasks"]);
    assert!(names.iter().any(|name| name == "pi_tasks"));
    reopened.close(context()).await.unwrap();
}

// "rejects an invalid prefix before creating the database"
#[tokio::test]
async fn rejects_an_invalid_prefix_before_creating_the_database() {
    let directory = tempfile::tempdir().unwrap();
    let database_directory = directory.path().join("nested");
    let result = open_sqlite_storage(
        database_directory.join("storage.sqlite"),
        NodeSqliteStorageOptions {
            prefix: Some("bad-prefix".to_owned()),
            ..options()
        },
    )
    .await;
    assert!(error_text(result).contains("Invalid SQLite schema prefix \"bad-prefix\""));
    assert!(!database_directory.exists());

    let reserved = open_sqlite_storage(
        directory.path().join("reserved.sqlite"),
        NodeSqliteStorageOptions {
            prefix: Some("SQLITE_x".to_owned()),
            ..options()
        },
    )
    .await;
    assert!(error_text(reserved).contains("is reserved"));
}

// "rejects persisted metadata corruption on reopen"
#[tokio::test]
async fn rejects_persisted_metadata_corruption_on_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = db_path(&directory);
    open(&path).await.close(context()).await.unwrap();
    Connection::open(&path)
        .unwrap()
        .execute_batch("DELETE FROM durable_metadata")
        .unwrap();
    assert!(error_text(open_sqlite_storage(&path, options()).await)
        .contains("Durable SQLite metadata is missing"));
}

// "rejects a document whose required base is missing"
#[tokio::test]
async fn rejects_a_document_whose_required_base_is_missing() {
    let directory = tempfile::tempdir().unwrap();
    let path = db_path(&directory);
    let storage = open(&path).await;
    create_root(&storage).await;
    let id = storage.mint_id().await.unwrap();
    commit(
        &storage,
        vec![create_document(
            id,
            "corrupt",
            base(1, json!({ "retained": true })),
        )],
    )
    .await;
    Connection::open(&path)
        .unwrap()
        .execute(
            "DELETE FROM document_revisions WHERE document_id = ?",
            [id as i64],
        )
        .unwrap();
    let result = storage
        .document(DocumentId(id), DocumentPoint::Current, context())
        .await;
    assert!(error_text(result).contains(&format!("Document {id} is missing a required base")));
    storage.close(context()).await.unwrap();
}

// "replays detached root replacements and follow-up edits while rejecting corrupt operations"
// Deviation: the TypeScript case also applies a `["m", ["rows"], [1, 0]]` reorder op; the Rust pi-chord
// delta port has no `m` op (see the report), so that op is left out.
#[tokio::test]
async fn replays_detached_root_replacements_and_follow_up_edits_while_rejecting_corrupt_operations()
{
    let directory = tempfile::tempdir().unwrap();
    let path = db_path(&directory);
    let storage = open(&path).await;
    create_root(&storage).await;
    let id = storage.mint_id().await.unwrap();
    commit(
        &storage,
        vec![create_document(
            id,
            "replay",
            base(1, json!({ "nested": { "value": 1 }, "rows": [] })),
        )],
    )
    .await;
    commit(
        &storage,
        vec![change_document(
            id,
            delta(
                1,
                json!([["r", { "nested": { "value": 2 }, "rows": [{ "id": 1 }] }]]),
            ),
        )],
    )
    .await;
    commit(
        &storage,
        vec![change_document(
            id,
            delta(
                1,
                json!([
                    ["s", ["nested", "value"], 3],
                    ["p", ["rows"], 1, 0, [{ "id": 2 }]],
                ]),
            ),
        )],
    )
    .await;
    commit(
        &storage,
        vec![change_document(
            id,
            delta(1, json!([["s", ["nested", "value"], 4]])),
        )],
    )
    .await;

    let expected = json!({ "nested": { "value": 4 }, "rows": [{ "id": 1 }, { "id": 2 }] });
    let mut first = storage
        .document(DocumentId(id), DocumentPoint::Current, context())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(Value::Object(first.value.clone()), expected);
    assert_eq!(first.deltas_since_base, 3);
    // Mutating a returned value never reaches storage.
    first.value["nested"]["value"] = json!(99);
    let second = storage
        .document(DocumentId(id), DocumentPoint::Current, context())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(Value::Object(second.value), expected);

    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE document_revisions SET content = ? WHERE document_id = ? AND seq =
                (SELECT max(seq) FROM document_revisions WHERE document_id = ?)",
            rusqlite::params![r#"[["unknown"]]"#, id as i64, id as i64],
        )
        .unwrap();
    let result = storage
        .document(DocumentId(id), DocumentPoint::Current, context())
        .await;
    assert!(error_text(result).contains("unknown op verb"));
    storage.close(context()).await.unwrap();
}

// "rolls SQL rows and sequence allocation back as one transaction"
// The TypeScript case fails the commit with a circular value (not representable in Rust); here a trigger
// makes the second table write fail after the first one succeeded.
#[tokio::test]
async fn rolls_sql_rows_and_sequence_allocation_back_as_one_transaction() {
    let directory = tempfile::tempdir().unwrap();
    let path = db_path(&directory);
    let storage = open(&path).await;
    create_root(&storage).await;
    let transient_id = storage.mint_id().await.unwrap();
    let transient_task_id = storage.mint_id().await.unwrap();
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_task BEFORE INSERT ON tasks BEGIN SELECT RAISE(ABORT, 'controlled task failure'); END",
        )
        .unwrap();
    let result = storage
        .commit(
            &[
                entry_write(transient_id, None),
                StorageWrite::Task {
                    value: pending_task(transient_task_id),
                },
            ],
            context(),
        )
        .await;
    assert!(error_text(result).contains("controlled task failure"));
    assert_eq!(
        storage
            .entry(EntryId(transient_id), context())
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        storage
            .task(TaskId(transient_task_id), context())
            .await
            .unwrap(),
        None
    );
    let committed_id = storage.mint_id().await.unwrap();
    assert_eq!(
        commit(&storage, vec![entry_write(committed_id, None)]).await,
        Seq(2)
    );

    let db = read_only(&path);
    assert_eq!(scalar(&db, "SELECT count(*) FROM entries"), 1);
    assert_eq!(scalar(&db, "SELECT count(*) FROM record_ids"), 2);
    assert_eq!(
        scalar(
            &db,
            "SELECT next_seq FROM durable_metadata WHERE singleton = 1"
        ),
        3
    );
    drop(db);
    storage.close(context()).await.unwrap();
}

// "reconstructs recent and ancient rewindable points after reopen"
#[tokio::test]
async fn reconstructs_recent_and_ancient_rewindable_points_after_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = db_path(&directory);
    let storage = open(&path).await;
    create_root(&storage).await;
    let id = storage.mint_id().await.unwrap();
    let record: DocumentCreate = serde_json::from_value(json!({
        "id": id,
        "kind": "history",
        "scope": { "kind": "conversation", "conversationId": 1 },
        "history": "rewindable",
        "fork": "asOf",
    }))
    .unwrap();
    let created_at = commit(
        &storage,
        vec![StorageWrite::DocumentCreate {
            record,
            content: base(1, json!({ "count": 0 })),
        }],
    )
    .await;
    let mut ancient_at = created_at;
    let mut recent_at = created_at;
    for count in 1..=40 {
        let content = if count == 20 {
            base(1, json!({ "count": count }))
        } else {
            delta(1, json!([["s", ["count"], count]]))
        };
        recent_at = commit(&storage, vec![change_document(id, content)]).await;
        if count == 5 {
            ancient_at = recent_at;
        }
    }
    storage.close(context()).await.unwrap();
    let reopened = open(&path).await;
    let at = |seq: Seq| reopened.document(DocumentId(id), DocumentPoint::At(seq), context());
    assert_eq!(
        Value::Object(at(ancient_at).await.unwrap().unwrap().value),
        json!({ "count": 5 })
    );
    assert_eq!(
        Value::Object(at(recent_at).await.unwrap().unwrap().value),
        json!({ "count": 40 })
    );
    reopened.close(context()).await.unwrap();
}

fn plan(connection: &Connection, sql: &str, params: impl rusqlite::Params) -> String {
    let mut statement = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap();
    let rows: Vec<String> = statement
        .query_map(params, |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<std::result::Result<_, _>>()
        .unwrap();
    rows.join("\n")
}

// "uses indexes for exact addresses, exact scopes, entry history, and document revision tails"
#[tokio::test]
async fn uses_indexes_for_exact_addresses_exact_scopes_entry_history_and_document_revision_tails() {
    let directory = tempfile::tempdir().unwrap();
    let path = db_path(&directory);
    open(&path).await.close(context()).await.unwrap();
    let db = read_only(&path);
    let details = [
        plan(
            &db,
            "SELECT record FROM documents
                WHERE kind = ? AND scope_kind = ? AND owner_id = ? AND family = ? AND key_value = ?
                AND retired_at IS NULL ORDER BY created_at DESC LIMIT 1",
            rusqlite::params!["kind", "session", 0, 0, ""],
        ),
        plan(
            &db,
            "SELECT record FROM documents
                WHERE kind = ? AND scope_kind = ? AND owner_id = ? AND family = ? AND key_value = ?
                AND created_at <= ? AND (retired_at IS NULL OR retired_at > ?)
                ORDER BY created_at DESC LIMIT 1",
            rusqlite::params!["kind", "conversation", 1, 0, "", 10, 10],
        ),
        plan(
            &db,
            "SELECT record FROM documents
                WHERE scope_kind = ? AND owner_id = ? AND kind = ? AND id > ? ORDER BY id LIMIT ?",
            rusqlite::params!["task", 1, "kind", 0, 10],
        ),
        plan(
            &db,
            "SELECT record FROM entries WHERE conversation_id = ? AND id <= ? ORDER BY id DESC LIMIT ?",
            rusqlite::params![1, 10, 10],
        ),
        plan(
            &db,
            "SELECT record FROM entries
                WHERE conversation_id = ? AND head IS NOT NULL AND id <= ? ORDER BY id DESC LIMIT 1",
            rusqlite::params![1, 10],
        ),
        plan(
            &db,
            "SELECT record FROM tasks WHERE status = ? AND id > ? ORDER BY id LIMIT ?",
            rusqlite::params!["pending", 0, 10],
        ),
        plan(
            &db,
            "SELECT seq, kind, version, content FROM document_revisions
                WHERE document_id = ? AND kind = 'base' AND seq <= ? ORDER BY seq DESC LIMIT 1",
            rusqlite::params![1, 10],
        ),
        plan(
            &db,
            "SELECT seq, kind, version, content FROM document_revisions
                WHERE document_id = ? AND seq > ? AND seq <= ? ORDER BY seq",
            rusqlite::params![1, 5, 10],
        ),
    ];
    assert!(
        details[0].contains("documents_by_address"),
        "{}",
        details[0]
    );
    assert!(
        details[1].contains("documents_by_address"),
        "{}",
        details[1]
    );
    assert!(
        details[2].contains("documents_by_scope_kind"),
        "{}",
        details[2]
    );
    assert!(
        details[3].contains("entries_by_conversation"),
        "{}",
        details[3]
    );
    assert!(
        details[4].contains("entry_heads_by_conversation"),
        "{}",
        details[4]
    );
    assert!(details[5].contains("tasks_by_status"), "{}", details[5]);
    assert!(
        details[6].contains("document_revisions_by_kind"),
        "{}",
        details[6]
    );
    assert!(
        details[7].contains("sqlite_autoindex_document_revisions_1"),
        "{}",
        details[7]
    );
    for detail in &details[..3] {
        assert!(!detail.contains("SCAN documents"), "{detail}");
    }
    assert!(
        !details[7].contains("SCAN document_revisions"),
        "{}",
        details[7]
    );
}

fn revision_count(path: &Path, document_id: u64) -> i64 {
    read_only(path)
        .query_row(
            "SELECT count(*) FROM document_revisions WHERE document_id = ?",
            [document_id as i64],
            |row| row.get(0),
        )
        .unwrap()
}

// "reclaims current-only revisions only after a base or retirement"
#[tokio::test]
async fn reclaims_current_only_revisions_only_after_a_base_or_retirement() {
    let directory = tempfile::tempdir().unwrap();
    let path = db_path(&directory);
    let storage = open(&path).await;
    create_root(&storage).await;
    let id = storage.mint_id().await.unwrap();
    commit(
        &storage,
        vec![create_document(
            id,
            "latest",
            base(1, json!({ "count": 0 })),
        )],
    )
    .await;
    for count in 1..=10 {
        commit(
            &storage,
            vec![change_document(
                id,
                delta(1, json!([["s", ["count"], count]])),
            )],
        )
        .await;
    }
    assert_eq!(revision_count(&path, id), 11);
    let content: String = read_only(&path)
        .query_row(
            "SELECT content FROM document_revisions WHERE document_id = ? AND kind = 'delta' ORDER BY seq DESC LIMIT 1",
            [id as i64],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&content).unwrap(),
        json!([["s", ["count"], 10]])
    );
    commit(
        &storage,
        vec![change_document(id, base(1, json!({ "count": 11 })))],
    )
    .await;
    assert_eq!(revision_count(&path, id), 1);
    commit(
        &storage,
        vec![change_document(
            id,
            delta(1, json!([["r", { "count": 12 }]])),
        )],
    )
    .await;
    assert_eq!(revision_count(&path, id), 2);
    commit(
        &storage,
        vec![StorageWrite::DocumentRetire { id: DocumentId(id) }],
    )
    .await;
    assert_eq!(revision_count(&path, id), 0);
    storage.close(context()).await.unwrap();
}

// "auto-checkpoints WAL frames and truncates the WAL on close"
#[tokio::test]
async fn auto_checkpoints_wal_frames_and_truncates_the_wal_on_close() {
    let directory = tempfile::tempdir().unwrap();
    let path = db_path(&directory);
    let storage = open_sqlite_storage(
        &path,
        NodeSqliteStorageOptions {
            wal_auto_checkpoint_pages: 1,
            ..options()
        },
    )
    .await
    .unwrap();
    create_root(&storage).await;
    for index in 0..20 {
        let id = storage.mint_id().await.unwrap();
        commit(
            &storage,
            vec![entry_write(
                id,
                Some(json!({ "text": "x".repeat(32 * 1024), "index": index })),
            )],
        )
        .await;
    }
    let wal_path = PathBuf::from(format!("{}-wal", path.display()));
    assert!(std::fs::metadata(&wal_path).unwrap().len() < 512 * 1024);
    let observer = read_only(&path);
    assert_eq!(scalar(&observer, "SELECT count(*) FROM entries"), 20);
    storage.close(context()).await.unwrap();
    assert_eq!(std::fs::metadata(&wal_path).unwrap().len(), 0);
    drop(observer);
}

// "reuses pages released by current-only checkpoints"
#[tokio::test]
async fn reuses_pages_released_by_current_only_checkpoints() {
    let directory = tempfile::tempdir().unwrap();
    let path = db_path(&directory);
    let storage = open(&path).await;
    create_root(&storage).await;
    let id = storage.mint_id().await.unwrap();
    let large = "x".repeat(512 * 1024);
    commit(
        &storage,
        vec![create_document(
            id,
            "reuse",
            base(1, json!({ "text": large })),
        )],
    )
    .await;
    commit(
        &storage,
        vec![change_document(id, base(1, json!({ "text": "small" })))],
    )
    .await;
    let (pages_after_delete, free_after_delete) = {
        let before = read_only(&path);
        (
            scalar(&before, "SELECT page_count FROM pragma_page_count()"),
            scalar(
                &before,
                "SELECT freelist_count FROM pragma_freelist_count()",
            ),
        )
    };
    assert!(free_after_delete > 0);
    commit(
        &storage,
        vec![change_document(id, base(1, json!({ "text": large })))],
    )
    .await;
    let after = read_only(&path);
    let pages_after_reuse = scalar(&after, "SELECT page_count FROM pragma_page_count()");
    let free_after_reuse = scalar(&after, "SELECT freelist_count FROM pragma_freelist_count()");
    assert!(pages_after_reuse <= pages_after_delete + 2);
    assert!(free_after_reuse < free_after_delete);
    drop(after);
    storage.close(context()).await.unwrap();
}

// "keeps representative row and document storage bounded"
#[tokio::test]
async fn keeps_representative_row_and_document_storage_bounded() {
    let directory = tempfile::tempdir().unwrap();
    let path = db_path(&directory);
    let storage = open(&path).await;
    create_root(&storage).await;
    for index in 0..100 {
        let id = storage.mint_id().await.unwrap();
        commit(
            &storage,
            vec![entry_write(
                id,
                Some(json!({ "index": index, "text": "x".repeat(1_024) })),
            )],
        )
        .await;
    }
    let document_id = storage.mint_id().await.unwrap();
    let record: DocumentCreate = serde_json::from_value(json!({
        "id": document_id,
        "kind": "size.history",
        "scope": { "kind": "conversation", "conversationId": 1 },
        "history": "rewindable",
        "fork": "asOf",
    }))
    .unwrap();
    commit(
        &storage,
        vec![StorageWrite::DocumentCreate {
            record,
            content: base(1, json!({ "count": 0 })),
        }],
    )
    .await;
    for count in 1..=100 {
        commit(
            &storage,
            vec![change_document(
                document_id,
                delta(1, json!([["s", ["count"], count]])),
            )],
        )
        .await;
    }
    storage.close(context()).await.unwrap();
    assert!(std::fs::metadata(&path).unwrap().len() < 1024 * 1024);
}

// ─── sqlite-facade.test.ts (the parts that are behavior of the storage) ──────────────────────

// "prepares each storage statement once per connection and reuses it across transactions" has no
// counterpart (statements are cached by the connection); its storage behavior is covered here.
#[tokio::test]
async fn reuses_statements_across_transactions_and_rejects_duplicate_ids() {
    let storage = open_sqlite_storage(":memory:", options()).await.unwrap();
    create_root(&storage).await;
    let writes: Vec<StorageWrite> = (2..102).map(|id| entry_write(id, None)).collect();
    commit(&storage, writes).await;
    commit(&storage, vec![entry_write(102, None)]).await;
    let kind = |id: u64| storage.entry(EntryId(id), context());
    assert_eq!(kind(2).await.unwrap().unwrap().entry.kind, "message");
    assert_eq!(kind(102).await.unwrap().unwrap().entry.id, EntryId(102));
    let duplicate = storage
        .commit(
            &[StorageWrite::Conversation {
                value: ConversationRecord {
                    id: ROOT_CONVERSATION_ID,
                    parent: None,
                    owner: None,
                },
            }],
            context(),
        )
        .await;
    assert!(error_text(duplicate).contains("ID 1 already belongs to conversation"));
    assert!(kind(2).await.unwrap().is_some());
    storage.close(context()).await.unwrap();
}

// "serializes concurrent transactions" / "runs operations in call order ..." / "queues ordinary operations
// behind an active transaction": concurrent commits and reads are serialized by the connection mutex.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn serializes_concurrent_commits_and_reads() {
    let storage = Arc::new(open_sqlite_storage(":memory:", options()).await.unwrap());
    create_root(storage.as_ref()).await;
    let mut tasks = Vec::new();
    for index in 0..32u64 {
        let storage = storage.clone();
        tasks.push(tokio::spawn(async move {
            let seq = storage
                .commit(
                    &[entry_write(1000 + index, Some(json!({ "index": index })))],
                    context(),
                )
                .await
                .expect("commit");
            let read = storage
                .entry(EntryId(1000 + index), context())
                .await
                .expect("read");
            assert_eq!(read.expect("own commit is visible").commit_seq, seq);
            seq
        }));
    }
    let mut seqs: Vec<u64> = Vec::new();
    for task in tasks {
        seqs.push(task.await.unwrap().0);
    }
    seqs.sort_unstable();
    assert_eq!(seqs, (2..34).collect::<Vec<u64>>());
    let page = storage
        .scan_entries(&EntryQuery::new(ROOT_CONVERSATION_ID), 100, None, context())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 32);
    storage.close(context()).await.unwrap();
}

// "lets admitted multi-query reads finish before storage closes"
#[tokio::test]
async fn lets_admitted_multi_query_reads_finish_before_storage_closes() {
    let storage = open_sqlite_storage(":memory:", options()).await.unwrap();
    commit(
        &storage,
        vec![
            StorageWrite::Conversation {
                value: ConversationRecord {
                    id: ROOT_CONVERSATION_ID,
                    parent: None,
                    owner: None,
                },
            },
            entry_write(2, None),
        ],
    )
    .await;
    let query = EntryQuery::new(ROOT_CONVERSATION_ID);
    let (scan, visible, head, closed, closed_again) = tokio::join!(
        storage.scan_entries(&query, 10, None, context()),
        storage.visible_entry(ROOT_CONVERSATION_ID, EntryId(2), context()),
        storage.find_latest_head_marker(ROOT_CONVERSATION_ID, None, context()),
        storage.close(context()),
        storage.close(context()),
    );
    assert_eq!(
        scan.unwrap()
            .items
            .iter()
            .map(|item| item.id)
            .collect::<Vec<_>>(),
        vec![EntryId(2)]
    );
    assert_eq!(visible.unwrap().unwrap().entry.kind, "message");
    assert_eq!(head.unwrap(), None);
    closed.unwrap();
    closed_again.unwrap();
    let after = storage.scan_entries(&query, 10, None, context()).await;
    assert!(error_text(after).contains("SqliteStorage is closed"));
    assert!(error_text(storage.mint_id().await).contains("SqliteStorage is closed"));
    storage.close(context()).await.unwrap();
}

// "awaits async transaction settlement and adopts IDs only after success"
#[tokio::test]
async fn adopts_ids_only_after_a_successful_commit() {
    let storage = open_sqlite_storage(":memory:", options()).await.unwrap();
    assert_eq!(commit(&storage, vec![entry_write(100, None)]).await, Seq(1));
    assert_eq!(storage.mint_id().await.unwrap(), 101);
    let rejected = storage
        .commit(
            &[
                entry_write(200, None),
                StorageWrite::Task {
                    value: pending_task(100),
                },
            ],
            context(),
        )
        .await;
    assert!(error_text(rejected).contains("ID 100 already belongs to entry"));
    assert_eq!(storage.mint_id().await.unwrap(), 102);
    assert_eq!(storage.entry(EntryId(200), context()).await.unwrap(), None);
    assert_eq!(commit(&storage, vec![entry_write(300, None)]).await, Seq(2));
    assert_eq!(storage.mint_id().await.unwrap(), 301);
    storage.close(context()).await.unwrap();
}

// "reads a document from one committed state while a commit replaces its base"
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reads_a_document_from_one_committed_state_while_a_commit_replaces_its_base() {
    for round in 0..16 {
        let storage = Arc::new(open_sqlite_storage(":memory:", options()).await.unwrap());
        commit(
            storage.as_ref(),
            vec![create_document(
                5,
                "replaced",
                base(1, json!({ "value": 1 })),
            )],
        )
        .await;
        let reader = {
            let storage = storage.clone();
            tokio::spawn(async move {
                for _ in 0..round {
                    tokio::task::yield_now().await;
                }
                storage
                    .document(DocumentId(5), DocumentPoint::Current, context())
                    .await
            })
        };
        let writer = {
            let storage = storage.clone();
            tokio::spawn(async move {
                storage
                    .commit(
                        &[change_document(5, base(1, json!({ "value": 2 })))],
                        context(),
                    )
                    .await
            })
        };
        let stored = reader.await.unwrap().unwrap().unwrap();
        writer.await.unwrap().unwrap();
        let value = Value::Object(stored.value);
        assert!(
            value == json!({ "value": 1 }) || value == json!({ "value": 2 }),
            "{value}"
        );
        storage.close(context()).await.unwrap();
    }
}

// Not in the TypeScript tests: fork copies resolve inside the commit transaction.
#[tokio::test]
async fn document_copy_resolves_the_source_inside_the_commit() {
    let storage = open_sqlite_storage(":memory:", options()).await.unwrap();
    commit(
        &storage,
        vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }],
    )
    .await;
    let record = |id: u64, conversation: u64| -> DocumentCreate {
        serde_json::from_value(json!({
            "id": id, "kind": "forked", "scope": { "kind": "conversation", "conversationId": conversation },
            "history": "rewindable", "fork": "asOf",
        }))
        .unwrap()
    };
    commit(
        &storage,
        vec![
            StorageWrite::Conversation {
                value: serde_json::from_value(
                    json!({ "id": 9, "parent": { "conversationId": 1, "at": 1 } }),
                )
                .unwrap(),
            },
            StorageWrite::DocumentCreate {
                record: record(10, 1),
                content: base(3, json!({ "n": 1 })),
            },
        ],
    )
    .await;
    let source_at = commit(
        &storage,
        vec![change_document(10, delta(3, json!([["s", ["n"], 2]])))],
    )
    .await;
    commit(
        &storage,
        vec![StorageWrite::DocumentCopy {
            record: record(11, 9),
            source: pi_durable::types::DocumentCopySource {
                id: DocumentId(10),
                at: DocumentPoint::At(source_at),
            },
        }],
    )
    .await;
    let copy = storage
        .document(DocumentId(11), DocumentPoint::Current, context())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (copy.version, Value::Object(copy.value)),
        (3, json!({ "n": 2 }))
    );

    let bad = storage
        .commit(
            &[StorageWrite::DocumentCopy {
                record: record(12, 13),
                source: pi_durable::types::DocumentCopySource {
                    id: DocumentId(99),
                    at: DocumentPoint::Current,
                },
            }],
            context(),
        )
        .await;
    let error: Error = bad.expect_err("copy of an unknown source is rejected");
    assert_eq!(error.to_string(), "Document copy 12 was rejected");
    assert_eq!(
        error.cause().unwrap().to_string(),
        "Fork source document 99 cannot be read"
    );
    assert_eq!(
        storage
            .document(DocumentId(12), DocumentPoint::Current, context())
            .await
            .unwrap()
            .map(|d| d.version),
        None
    );
    storage.close(context()).await.unwrap();
}
