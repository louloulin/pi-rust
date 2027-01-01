//! SQLite implementation of the durable storage contract. Port of `src/storage/sqlite/storage.ts`.
//!
//! The TypeScript package funnels all SQL through an asynchronous facade so it can run on Node and on
//! Cloudflare Durable Objects. The Rust port has one backend, so it does not port the facade: the
//! storage logic below is synchronous over a `rusqlite::Connection`, and every [`Storage`] method runs
//! it on `tokio::task::spawn_blocking` behind one mutex. That mutex serializes all operations on the
//! single connection (the equivalent of the Node adapter's operation queue).
//!
//! Admission and close: every operation is admitted (counted) before it is spawned and keeps its
//! admission until the blocking work ends. [`SqliteStorage::close`] marks the storage closed, waits for
//! the admitted operations to drain, checkpoints the WAL and closes the connection, so work that was
//! admitted before `close` never reaches a closed database.
//!
//! The database is row- and JSON-compatible with the TypeScript implementation.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use pi_chord::context::Context;
use pi_chord::delta::{apply, ops_from_json, ops_to_json};
use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, TransactionBehavior};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::Notify;

use super::migrations::apply_current_sqlite_migrations;
use super::schema::{create_sqlite_schema, SqliteSchema};
use crate::error::{Error, Result};
use crate::ids::{
    ConversationId, DocumentId, EntryId, Seq, SubmissionId, TaskId, MAX_SAFE_INTEGER,
};
use crate::storage::scan::{next_cursor, optional_cursor_after, scan_start, ScanStart};
use crate::types::{
    ConversationQuery, ConversationRecord, Cursor, DocumentAddress, DocumentContent,
    DocumentCopySource, DocumentCreate, DocumentPoint, DocumentQuery, DocumentRecord,
    DocumentScope, EntryQuery, EntryRecord, JsonObject, Page, ScanOrder, Storage, StorageWrite,
    StoredDocument, StoredEntry, SubmissionQuery, SubmissionRecord, SubmissionStatus, TaskQuery,
    TaskRecord,
};

const CLOSED_MESSAGE: &str = "SqliteStorage is closed";
const MAX_SAFE_I64: i64 = MAX_SAFE_INTEGER as i64;

/// Options of [`SqliteStorage`].
#[derive(Clone, Default, Debug)]
pub struct SqliteStorageOptions {
    /// Prefix for every table and index in the durable schema. It must be a SQLite identifier and must
    /// not use SQLite's reserved `sqlite_` prefix. Existing data is not migrated when this changes.
    pub prefix: Option<String>,
}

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

    fn parse(text: &str) -> Result<Self> {
        match text {
            "conversation" => Ok(TableName::Conversation),
            "entry" => Ok(TableName::Entry),
            "task" => Ok(TableName::Task),
            "submission" => Ok(TableName::Submission),
            "document" => Ok(TableName::Document),
            other => Err(Error::msg(format!("Unknown record type {other}"))),
        }
    }
}

#[derive(Clone, Default)]
struct DocumentAction {
    create: Option<DocumentCreate>,
    copy: Option<DocumentCopySource>,
    content: Option<DocumentContent>,
    retire: bool,
}

type DocumentActions = Vec<(DocumentId, DocumentAction)>;

fn closed_error() -> Error {
    Error::msg(CLOSED_MESSAGE)
}

// ─── encoding helpers ─────────────────────────────────────────────────────────────────────────

fn encode_json<T: serde::Serialize + ?Sized>(value: &T) -> Result<String> {
    Ok(serde_json::to_string(value)?)
}

/// JSON encoding of an indexed string: keeps indexed identities lossless across SQLite bindings.
fn encode_indexed_string(value: &str) -> String {
    // Serializing a `str` cannot fail.
    serde_json::to_string(value).unwrap_or_default()
}

fn parse_json<T: DeserializeOwned>(text: &str) -> Result<T> {
    Ok(serde_json::from_str(text)?)
}

fn sql_id(id: u64) -> SqlValue {
    SqlValue::Integer(id as i64)
}

fn submission_status_text(status: SubmissionStatus) -> &'static str {
    match status {
        SubmissionStatus::Queued => "queued",
        SubmissionStatus::Placed => "placed",
        SubmissionStatus::Done => "done",
        SubmissionStatus::Unanswered => "unanswered",
    }
}

/// Parse a page of rows holding one JSON `record` column.
fn json_rows<T: DeserializeOwned>(
    conn: &Connection,
    sql: &str,
    values: Vec<SqlValue>,
) -> Result<Vec<T>> {
    let mut statement = conn.prepare_cached(sql)?;
    let texts = statement
        .query_map(params_from_iter(values), |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<String>, _>>()?;
    texts.iter().map(|text| parse_json(text)).collect()
}

fn json_row<T: DeserializeOwned>(
    conn: &Connection,
    sql: &str,
    values: Vec<SqlValue>,
) -> Result<Option<T>> {
    let mut statement = conn.prepare_cached(sql)?;
    let text = statement
        .query_row(params_from_iter(values), |row| row.get::<_, String>(0))
        .optional()?;
    text.map(|text| parse_json(&text)).transpose()
}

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

/// The first `limit` of up to `limit + 1` fetched values, with a continuation when more remain.
fn page<T: HasId>(mut values: Vec<T>, limit: usize, order: ScanOrder) -> Page<T> {
    if values.len() <= limit {
        return Page {
            items: values,
            next: None,
        };
    }
    values.truncate(limit);
    let next = values
        .last()
        .map(|last| next_cursor(last.id_number(), order));
    Page {
        items: values,
        next,
    }
}

/// The ID condition, its parameter, and the `ORDER BY` direction of a table scan.
fn scan_sql(start: &ScanStart) -> (&'static str, i64, &'static str) {
    match start.order {
        ScanOrder::Ascending => ("id > ?", start.after.unwrap_or(-1), "ASC"),
        ScanOrder::Descending => ("id < ?", start.after.unwrap_or(MAX_SAFE_I64), "DESC"),
    }
}

fn scope_columns(scope: &DocumentScope) -> (&'static str, i64) {
    match scope {
        DocumentScope::Session => ("session", 0),
        DocumentScope::Conversation { conversation_id } => {
            ("conversation", conversation_id.0 as i64)
        }
        DocumentScope::Task { task_id } => ("task", task_id.0 as i64),
    }
}

struct AddressParts {
    kind: String,
    scope_kind: &'static str,
    owner_id: i64,
    family: i64,
    key_value: String,
}

fn address_parts(address: &DocumentAddress) -> AddressParts {
    let (scope_kind, owner_id) = scope_columns(&address.scope);
    AddressParts {
        kind: encode_indexed_string(&address.kind),
        scope_kind,
        owner_id,
        family: i64::from(address.key.is_some()),
        key_value: encode_indexed_string(address.key.as_deref().unwrap_or("")),
    }
}

fn address_key(address: &DocumentAddress) -> String {
    let parts = address_parts(address);
    format!(
        "{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}",
        parts.kind, parts.scope_kind, parts.owner_id, parts.family, parts.key_value
    )
}

fn is_alive_at(record: &DocumentRecord, at: DocumentPoint) -> bool {
    match at {
        DocumentPoint::Current => record.retired_at.is_none(),
        DocumentPoint::At(seq) => {
            record.created_at <= seq && record.retired_at.is_none_or(|retired| seq < retired)
        }
    }
}

fn write_id(write: &StorageWrite) -> Option<u64> {
    match write {
        StorageWrite::Conversation { value } => Some(value.id.0),
        StorageWrite::Entry { value } => Some(value.id.0),
        StorageWrite::Task { value } => Some(value.id.0),
        StorageWrite::Submission { value } => Some(value.id.0),
        StorageWrite::DocumentCreate { record, .. } | StorageWrite::DocumentCopy { record, .. } => {
            Some(record.id.0)
        }
        StorageWrite::DocumentChange { .. } | StorageWrite::DocumentRetire { .. } => None,
    }
}

// ─── shared state ─────────────────────────────────────────────────────────────────────────────

struct Shared {
    connection: Mutex<Option<Connection>>,
    schema: SqliteSchema,
    next_id: AtomicU64,
    closed: AtomicBool,
    admitted: AtomicUsize,
    drained: Notify,
    /// Held by `close()`; the flag records that the connection is closed.
    close_gate: tokio::sync::Mutex<bool>,
}

/// One admitted operation; dropping it releases the admission and wakes `close`.
struct Admission {
    shared: Arc<Shared>,
}

impl Drop for Admission {
    fn drop(&mut self) {
        if self.shared.admitted.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.shared.drained.notify_waiters();
        }
    }
}

/// SQLite implementation of the durable storage contract.
pub struct SqliteStorage {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for SqliteStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteStorage")
            .field("closed", &self.shared.closed.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl SqliteStorage {
    /// Initialize storage over an owned SQLite connection: apply pending migrations and load the ID
    /// allocator. The connection is closed when initialization fails.
    pub async fn open_connection(
        connection: Connection,
        options: SqliteStorageOptions,
    ) -> Result<SqliteStorage> {
        let schema = create_sqlite_schema(options.prefix.as_deref())?;
        let schema_for_task = schema.clone();
        let (connection, next_id) =
            tokio::task::spawn_blocking(move || -> Result<(Connection, u64)> {
                let mut connection = connection;
                apply_current_sqlite_migrations(&mut connection, &schema_for_task)?;
                let (next_id, _) = read_metadata(&connection, &schema_for_task)?;
                Ok((connection, next_id))
            })
            .await
            .map_err(join_error)??;
        Ok(SqliteStorage {
            shared: Arc::new(Shared {
                connection: Mutex::new(Some(connection)),
                schema,
                next_id: AtomicU64::new(next_id),
                closed: AtomicBool::new(false),
                admitted: AtomicUsize::new(0),
                drained: Notify::new(),
                close_gate: tokio::sync::Mutex::new(false),
            }),
        })
    }

    fn assert_open(&self) -> Result<()> {
        if self.shared.closed.load(Ordering::SeqCst) {
            Err(closed_error())
        } else {
            Ok(())
        }
    }

    /// Admit one operation. The counter is raised before the closed flag is read, so a concurrent
    /// `close` either sees the admission or this call sees the closed flag.
    fn admit(&self) -> Result<Admission> {
        self.shared.admitted.fetch_add(1, Ordering::SeqCst);
        let admission = Admission {
            shared: self.shared.clone(),
        };
        self.assert_open()?;
        Ok(admission)
    }

    /// Run synchronous storage work on the blocking pool, serialized with every other operation.
    async fn run<T, F>(&self, work: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection, &SqliteSchema) -> Result<T> + Send + 'static,
    {
        let admission = self.admit()?;
        let shared = self.shared.clone();
        tokio::task::spawn_blocking(move || {
            let _admission = admission;
            let mut guard = shared.connection.lock();
            let connection = guard.as_mut().ok_or_else(closed_error)?;
            work(connection, &shared.schema)
        })
        .await
        .map_err(join_error)?
    }

    /// Close the database once admitted operations finish. Repeated calls wait for the first.
    pub async fn shutdown(&self) -> Result<()> {
        self.shared.closed.store(true, Ordering::SeqCst);
        let mut closed = self.shared.close_gate.lock().await;
        if *closed {
            return Ok(());
        }
        loop {
            let notified = self.shared.drained.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.shared.admitted.load(Ordering::SeqCst) == 0 {
                break;
            }
            notified.await;
        }
        let shared = self.shared.clone();
        let result = tokio::task::spawn_blocking(move || -> Result<()> {
            let Some(connection) = shared.connection.lock().take() else {
                return Ok(());
            };
            let checkpoint = connection
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
                .map_err(Error::from);
            let closed = connection.close().map_err(|(_, error)| Error::from(error));
            checkpoint.and(closed)
        })
        .await
        .map_err(join_error)?;
        *closed = true;
        result
    }
}

fn join_error(error: tokio::task::JoinError) -> Error {
    Error::msg(format!("SQLite task failed: {error}"))
}

fn read_metadata(conn: &Connection, schema: &SqliteSchema) -> Result<(u64, u64)> {
    let row: Option<(String, i64)> = conn
        .query_row(
            &format!(
                "SELECT next_id, next_seq FROM {} WHERE singleton = 1",
                schema.tables.durable_metadata
            ),
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((next_id, next_seq)) = row else {
        return Err(Error::msg("Durable SQLite metadata is missing"));
    };
    let next_id = next_id.parse::<u64>().map_err(|_| {
        Error::msg(format!(
            "Durable SQLite metadata has an invalid next_id {next_id:?}"
        ))
    })?;
    Ok((next_id, next_seq as u64))
}

// ─── Storage ──────────────────────────────────────────────────────────────────────────────────

#[async_trait]
impl Storage for SqliteStorage {
    async fn commit(&self, writes: &[StorageWrite], _context: &Context) -> Result<Seq> {
        self.assert_open()?;
        let writes = writes.to_vec();
        let actions = prepare_document_actions(&writes)?;
        let mut candidate = self.shared.next_id.load(Ordering::SeqCst);
        for write in &writes {
            if let Some(id) = write_id(write) {
                candidate = candidate.max(id + 1);
            }
        }
        let shared = self.shared.clone();
        self.run(move |conn, schema| {
            let transaction = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (stored_next_id, next_seq) = read_metadata(&transaction, schema)?;
            let committed = Seq(next_seq);
            check_global_ids(&transaction, schema, &writes)?;
            check_document_actions(&transaction, schema, &actions)?;
            for write in &writes {
                apply_table_write(&transaction, schema, write, committed)?;
            }
            apply_document_actions(&transaction, schema, &actions, committed)?;
            transaction.execute(
                &format!(
                    "UPDATE {} SET next_id = ?, next_seq = ? WHERE singleton = 1",
                    schema.tables.durable_metadata
                ),
                params![
                    stored_next_id.max(candidate).to_string(),
                    (next_seq + 1) as i64
                ],
            )?;
            transaction.commit()?;
            shared.next_id.fetch_max(candidate, Ordering::SeqCst);
            Ok(committed)
        })
        .await
    }

    async fn mint_id(&self) -> Result<u64> {
        self.assert_open()?;
        self.shared
            .next_id
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |next| {
                (next <= MAX_SAFE_INTEGER).then_some(next + 1)
            })
            .map_err(|_| Error::msg("ID space is exhausted"))
    }

    async fn conversation(
        &self,
        id: ConversationId,
        _context: &Context,
    ) -> Result<Option<ConversationRecord>> {
        self.run(move |conn, schema| read_conversation(conn, schema, id))
            .await
    }

    async fn scan_conversations(
        &self,
        query: &ConversationQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        _context: &Context,
    ) -> Result<Page<ConversationRecord>> {
        self.assert_open()?;
        let start = scan_start(query.order, cursor, ScanOrder::Ascending)?;
        let query = query.clone();
        self.run(move |conn, schema| {
            let (clause, param, direction) = scan_sql(&start);
            let mut clauses = vec![clause.to_owned()];
            let mut values = vec![SqlValue::Integer(param)];
            if let Some(owner) = query.owner_conversation_id {
                clauses.push("owner_conversation_id = ?".to_owned());
                values.push(sql_id(owner.0));
            }
            if let Some(owner) = query.owner_task_id {
                clauses.push("owner_task_id = ?".to_owned());
                values.push(sql_id(owner.0));
            }
            values.push(SqlValue::Integer(limit as i64 + 1));
            let rows = json_rows::<ConversationRecord>(
                conn,
                &format!(
                    "SELECT record FROM {} WHERE {} ORDER BY id {direction} LIMIT ?",
                    schema.tables.conversations,
                    clauses.join(" AND ")
                ),
                values,
            )?;
            Ok(page(rows, limit, start.order))
        })
        .await
    }

    async fn entry(&self, id: EntryId, _context: &Context) -> Result<Option<StoredEntry>> {
        self.run(move |conn, schema| read_entry_row(conn, schema, id))
            .await
    }

    async fn visible_entry(
        &self,
        conversation_id: ConversationId,
        id: EntryId,
        _context: &Context,
    ) -> Result<Option<StoredEntry>> {
        self.run(move |conn, schema| {
            let Some(mut conversation) = read_conversation(conn, schema, conversation_id)? else {
                return Err(unknown_conversation(conversation_id));
            };
            let Some(stored) = read_entry_row(conn, schema, id)? else {
                return Ok(None);
            };
            let mut upper = u64::MAX;
            while conversation.id != stored.entry.conversation_id {
                let Some(parent) = conversation.parent else {
                    return Ok(None);
                };
                upper = upper.min(parent.at.0);
                conversation = required_conversation(conn, schema, parent.conversation_id)?;
            }
            if stored.entry.id.0 > upper {
                return Ok(None);
            }
            Ok(Some(stored))
        })
        .await
    }

    async fn find_latest_head_marker(
        &self,
        conversation_id: ConversationId,
        at_or_before_entry_id: Option<EntryId>,
        _context: &Context,
    ) -> Result<Option<EntryRecord>> {
        self.run(move |conn, schema| {
            let Some(mut conversation) = read_conversation(conn, schema, conversation_id)? else {
                return Err(unknown_conversation(conversation_id));
            };
            let mut upper = at_or_before_entry_id.map(|id| id.0);
            loop {
                let row = match upper {
                    None => json_row::<EntryRecord>(
                        conn,
                        &format!(
                            "SELECT record FROM {} WHERE conversation_id = ? AND head IS NOT NULL ORDER BY id DESC LIMIT 1",
                            schema.tables.entries
                        ),
                        vec![sql_id(conversation.id.0)],
                    )?,
                    Some(upper) => json_row::<EntryRecord>(
                        conn,
                        &format!(
                            "SELECT record FROM {} WHERE conversation_id = ? AND head IS NOT NULL AND id <= ? ORDER BY id DESC LIMIT 1",
                            schema.tables.entries
                        ),
                        vec![sql_id(conversation.id.0), sql_id(upper)],
                    )?,
                };
                if row.is_some() {
                    return Ok(row);
                }
                let Some(parent) = conversation.parent else {
                    return Ok(None);
                };
                upper = Some(upper.map_or(parent.at.0, |upper| upper.min(parent.at.0)));
                conversation = required_conversation(conn, schema, parent.conversation_id)?;
            }
        })
        .await
    }

    async fn scan_entries(
        &self,
        query: &EntryQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        _context: &Context,
    ) -> Result<Page<EntryRecord>> {
        self.assert_open()?;
        let start = scan_start(query.order, cursor, ScanOrder::Descending)?;
        let query = query.clone();
        self.run(move |conn, schema| match start.order {
            ScanOrder::Ascending => {
                read_entries_ascending(conn, schema, &query, limit, start.after)
            }
            ScanOrder::Descending => {
                read_entries_descending(conn, schema, &query, limit, start.after)
            }
        })
        .await
    }

    async fn task(&self, id: TaskId, _context: &Context) -> Result<Option<TaskRecord>> {
        self.run(move |conn, schema| {
            json_row(
                conn,
                &format!("SELECT record FROM {} WHERE id = ?", schema.tables.tasks),
                vec![sql_id(id.0)],
            )
        })
        .await
    }

    async fn scan_tasks(
        &self,
        query: &TaskQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        _context: &Context,
    ) -> Result<Page<TaskRecord>> {
        self.assert_open()?;
        let start = scan_start(query.order, cursor, ScanOrder::Ascending)?;
        let query = query.clone();
        self.run(move |conn, schema| {
            let (clause, param, direction) = scan_sql(&start);
            let mut clauses = vec![clause.to_owned()];
            let mut values = vec![SqlValue::Integer(param)];
            if let Some(conversation_id) = query.conversation_id {
                clauses.push("conversation_id = ?".to_owned());
                values.push(sql_id(conversation_id.0));
            }
            if let Some(kind) = &query.kind {
                clauses.push("kind = ?".to_owned());
                values.push(SqlValue::Text(encode_indexed_string(kind)));
            }
            if let Some(status) = query.status {
                clauses.push("status = ?".to_owned());
                values.push(SqlValue::Text(status.as_str().to_owned()));
            }
            if let Some(flag) = query.abort_requested {
                clauses.push("abort_requested = ?".to_owned());
                values.push(SqlValue::Integer(i64::from(flag)));
            }
            if let Some(flag) = query.background {
                clauses.push("background = ?".to_owned());
                values.push(SqlValue::Integer(i64::from(flag)));
            }
            values.push(SqlValue::Integer(limit as i64 + 1));
            let rows = json_rows::<TaskRecord>(
                conn,
                &format!(
                    "SELECT record FROM {} WHERE {} ORDER BY id {direction} LIMIT ?",
                    schema.tables.tasks,
                    clauses.join(" AND ")
                ),
                values,
            )?;
            Ok(page(rows, limit, start.order))
        })
        .await
    }

    async fn submission(
        &self,
        id: SubmissionId,
        _context: &Context,
    ) -> Result<Option<SubmissionRecord>> {
        self.run(move |conn, schema| {
            json_row(
                conn,
                &format!(
                    "SELECT record FROM {} WHERE id = ?",
                    schema.tables.submissions
                ),
                vec![sql_id(id.0)],
            )
        })
        .await
    }

    async fn scan_submissions(
        &self,
        query: &SubmissionQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        _context: &Context,
    ) -> Result<Page<SubmissionRecord>> {
        self.assert_open()?;
        let start = scan_start(query.order, cursor, ScanOrder::Ascending)?;
        let query = query.clone();
        self.run(move |conn, schema| {
            let (clause, param, direction) = scan_sql(&start);
            let mut clauses = vec![clause.to_owned()];
            let mut values = vec![SqlValue::Integer(param)];
            if let Some(conversation_id) = query.conversation_id {
                clauses.push("conversation_id = ?".to_owned());
                values.push(sql_id(conversation_id.0));
            }
            if let Some(status) = query.status {
                clauses.push("status = ?".to_owned());
                values.push(SqlValue::Text(submission_status_text(status).to_owned()));
            }
            values.push(SqlValue::Integer(limit as i64 + 1));
            let rows = json_rows::<SubmissionRecord>(
                conn,
                &format!(
                    "SELECT record FROM {} WHERE {} ORDER BY id {direction} LIMIT ?",
                    schema.tables.submissions,
                    clauses.join(" AND ")
                ),
                values,
            )?;
            Ok(page(rows, limit, start.order))
        })
        .await
    }

    async fn submission_by_request(
        &self,
        conversation_id: ConversationId,
        request_id: &str,
        _context: &Context,
    ) -> Result<Option<SubmissionRecord>> {
        let request = encode_indexed_string(request_id);
        self.run(move |conn, schema| {
            json_row(
                conn,
                &format!(
                    "SELECT record FROM {} WHERE conversation_id = ? AND request_id = ?",
                    schema.tables.submissions
                ),
                vec![sql_id(conversation_id.0), SqlValue::Text(request)],
            )
        })
        .await
    }

    async fn find_document(
        &self,
        address: &DocumentAddress,
        at: DocumentPoint,
        _context: &Context,
    ) -> Result<Option<DocumentRecord>> {
        let parts = address_parts(address);
        self.run(move |conn, schema| {
            let documents = &schema.tables.documents;
            let sql = match at {
                DocumentPoint::Current => format!(
                    "SELECT record FROM {documents}
						WHERE kind = ? AND scope_kind = ? AND owner_id = ? AND family = ? AND key_value = ?
						AND retired_at IS NULL ORDER BY created_at DESC LIMIT 1"
                ),
                DocumentPoint::At(_) => format!(
                    "SELECT record FROM {documents}
						WHERE kind = ? AND scope_kind = ? AND owner_id = ? AND family = ? AND key_value = ?
						AND created_at <= ? AND (retired_at IS NULL OR retired_at > ?)
						ORDER BY created_at DESC LIMIT 1"
                ),
            };
            let mut values = vec![
                SqlValue::Text(parts.kind),
                SqlValue::Text(parts.scope_kind.to_owned()),
                SqlValue::Integer(parts.owner_id),
                SqlValue::Integer(parts.family),
                SqlValue::Text(parts.key_value),
            ];
            if let DocumentPoint::At(seq) = at {
                values.push(sql_id(seq.0));
                values.push(sql_id(seq.0));
            }
            json_row(conn, &sql, values)
        })
        .await
    }

    async fn document(
        &self,
        id: DocumentId,
        at: DocumentPoint,
        _context: &Context,
    ) -> Result<Option<StoredDocument>> {
        self.run(move |conn, schema| {
            // The record and revision queries must observe one committed state.
            let transaction = conn.transaction()?;
            let stored = materialize_document(&transaction, schema, id, at)?;
            transaction.commit()?;
            Ok(stored)
        })
        .await
    }

    async fn scan_documents(
        &self,
        query: &DocumentQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        _context: &Context,
    ) -> Result<Page<DocumentRecord>> {
        self.assert_open()?;
        let after = optional_cursor_after(cursor)?;
        let query = query.clone();
        self.run(move |conn, schema| {
            let (scope_kind, owner_id) = scope_columns(&query.scope);
            let mut clauses = vec!["scope_kind = ?", "owner_id = ?", "id > ?"];
            let mut values = vec![
                SqlValue::Text(scope_kind.to_owned()),
                SqlValue::Integer(owner_id),
                SqlValue::Integer(after.unwrap_or(-1)),
            ];
            if let Some(kind) = &query.kind {
                clauses.push("kind = ?");
                values.push(SqlValue::Text(encode_indexed_string(kind)));
            }
            match query.at {
                DocumentPoint::Current => clauses.push("retired_at IS NULL"),
                DocumentPoint::At(seq) => {
                    clauses.push("created_at <= ?");
                    clauses.push("(retired_at IS NULL OR retired_at > ?)");
                    values.push(sql_id(seq.0));
                    values.push(sql_id(seq.0));
                }
            }
            values.push(SqlValue::Integer(limit as i64 + 1));
            let rows = json_rows::<DocumentRecord>(
                conn,
                &format!(
                    "SELECT record FROM {} WHERE {} ORDER BY id LIMIT ?",
                    schema.tables.documents,
                    clauses.join(" AND ")
                ),
                values,
            )?;
            Ok(page(rows, limit, ScanOrder::Ascending))
        })
        .await
    }

    async fn close(&self, _context: &Context) -> Result<()> {
        self.shutdown().await
    }
}

// ─── reads ────────────────────────────────────────────────────────────────────────────────────

fn unknown_conversation(id: ConversationId) -> Error {
    Error::storage_request(format!("Unknown conversation: {id}"))
}

fn read_conversation(
    conn: &Connection,
    schema: &SqliteSchema,
    id: ConversationId,
) -> Result<Option<ConversationRecord>> {
    json_row(
        conn,
        &format!(
            "SELECT record FROM {} WHERE id = ?",
            schema.tables.conversations
        ),
        vec![sql_id(id.0)],
    )
}

/// A fork parent that must exist.
fn required_conversation(
    conn: &Connection,
    schema: &SqliteSchema,
    id: ConversationId,
) -> Result<ConversationRecord> {
    read_conversation(conn, schema, id)?
        .ok_or_else(|| Error::msg(format!("Conversation {id} is missing")))
}

fn read_entry_row(
    conn: &Connection,
    schema: &SqliteSchema,
    id: EntryId,
) -> Result<Option<StoredEntry>> {
    let mut statement = conn.prepare_cached(&format!(
        "SELECT record, commit_seq FROM {} WHERE id = ?",
        schema.tables.entries
    ))?;
    let row: Option<(String, i64)> = statement
        .query_row([id.0 as i64], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    row.map(|(record, commit_seq)| {
        Ok(StoredEntry {
            entry: parse_json(&record)?,
            commit_seq: Seq(commit_seq as u64),
        })
    })
    .transpose()
}

fn read_entries_descending(
    conn: &Connection,
    schema: &SqliteSchema,
    query: &EntryQuery,
    limit: usize,
    after: Option<i64>,
) -> Result<Page<EntryRecord>> {
    let Some(mut conversation) = read_conversation(conn, schema, query.conversation_id)? else {
        return Err(unknown_conversation(query.conversation_id));
    };
    let mut upper = query.max_entry_id.map(|id| id.0 as i64);
    if let Some(after) = after {
        upper = Some(upper.unwrap_or(MAX_SAFE_I64).min(after - 1));
    }
    let mut records: Vec<EntryRecord> = Vec::new();
    loop {
        let mut clauses = vec!["conversation_id = ?"];
        let mut values = vec![sql_id(conversation.id.0)];
        if let Some(min) = query.min_entry_id {
            clauses.push("id >= ?");
            values.push(sql_id(min.0));
        }
        if let Some(upper) = upper {
            clauses.push("id <= ?");
            values.push(SqlValue::Integer(upper));
        }
        values.push(SqlValue::Integer((limit + 1 - records.len()) as i64));
        records.extend(json_rows::<EntryRecord>(
            conn,
            &format!(
                "SELECT record FROM {} WHERE {} ORDER BY id DESC LIMIT ?",
                schema.tables.entries,
                clauses.join(" AND ")
            ),
            values,
        )?);
        let Some(parent) = conversation.parent else {
            break;
        };
        if records.len() > limit {
            break;
        }
        let bound = upper.map_or(parent.at.0 as i64, |upper| upper.min(parent.at.0 as i64));
        upper = Some(bound);
        if query.min_entry_id.is_some_and(|min| bound < min.0 as i64) {
            break;
        }
        conversation = required_conversation(conn, schema, parent.conversation_id)?;
    }
    Ok(page(records, limit, ScanOrder::Descending))
}

/// Oldest first: the fork chain's segments from the root conversation forward, each up to its fork point.
fn read_entries_ascending(
    conn: &Connection,
    schema: &SqliteSchema,
    query: &EntryQuery,
    limit: usize,
    after: Option<i64>,
) -> Result<Page<EntryRecord>> {
    let Some(mut conversation) = read_conversation(conn, schema, query.conversation_id)? else {
        return Err(unknown_conversation(query.conversation_id));
    };
    let mut segments: Vec<(ConversationId, Option<i64>)> = Vec::new();
    let mut upper = query.max_entry_id.map(|id| id.0 as i64);
    loop {
        segments.push((conversation.id, upper));
        let Some(parent) = conversation.parent else {
            break;
        };
        let bound = upper.map_or(parent.at.0 as i64, |upper| upper.min(parent.at.0 as i64));
        upper = Some(bound);
        if query.min_entry_id.is_some_and(|min| bound < min.0 as i64) {
            break;
        }
        conversation = required_conversation(conn, schema, parent.conversation_id)?;
    }
    let mut lower = query.min_entry_id.map(|id| id.0 as i64);
    if let Some(after) = after {
        lower = Some(lower.unwrap_or(after + 1).max(after + 1));
    }
    let mut records: Vec<EntryRecord> = Vec::new();
    for (conversation_id, upper) in segments.into_iter().rev() {
        let mut clauses = vec!["conversation_id = ?"];
        let mut values = vec![sql_id(conversation_id.0)];
        if let Some(lower) = lower {
            clauses.push("id >= ?");
            values.push(SqlValue::Integer(lower));
        }
        if let Some(upper) = upper {
            clauses.push("id <= ?");
            values.push(SqlValue::Integer(upper));
        }
        values.push(SqlValue::Integer((limit + 1 - records.len()) as i64));
        records.extend(json_rows::<EntryRecord>(
            conn,
            &format!(
                "SELECT record FROM {} WHERE {} ORDER BY id ASC LIMIT ?",
                schema.tables.entries,
                clauses.join(" AND ")
            ),
            values,
        )?);
        if records.len() > limit {
            break;
        }
    }
    Ok(page(records, limit, ScanOrder::Ascending))
}

fn materialize_document(
    conn: &Connection,
    schema: &SqliteSchema,
    id: DocumentId,
    at: DocumentPoint,
) -> Result<Option<StoredDocument>> {
    let Some(record) = json_row::<DocumentRecord>(
        conn,
        &format!(
            "SELECT record FROM {} WHERE id = ?",
            schema.tables.documents
        ),
        vec![sql_id(id.0)],
    )?
    else {
        return Ok(None);
    };
    if at != DocumentPoint::Current && record.is_current_only() {
        return Err(Error::storage_request(format!(
            "Document {id} does not retain historical content"
        )));
    }
    if !is_alive_at(&record, at) {
        return Ok(None);
    }
    let upper = match at {
        DocumentPoint::Current => MAX_SAFE_I64,
        DocumentPoint::At(seq) => seq.0 as i64,
    };
    let revisions = &schema.tables.document_revisions;
    let base: Option<(i64, i64, String)> = conn
        .prepare_cached(&format!(
            "SELECT seq, version, content FROM {revisions}
					WHERE document_id = ? AND kind = 'base' AND seq <= ? ORDER BY seq DESC LIMIT 1"
        ))?
        .query_row(params![id.0 as i64, upper], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    let Some((base_seq, base_version, base_content)) = base else {
        return Err(Error::msg(format!(
            "Document {id} is missing a required base"
        )));
    };
    let mut value: Value = Value::Object(parse_json::<JsonObject>(&base_content)?);
    let tail: Vec<(String, i64, String)> = {
        let mut statement = conn.prepare_cached(&format!(
            "SELECT kind, version, content FROM {revisions}
					WHERE document_id = ? AND seq > ? AND seq <= ? ORDER BY seq"
        ))?;
        let rows = statement.query_map(params![id.0 as i64, base_seq, upper], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
        rows.collect::<std::result::Result<_, _>>()?
    };
    for (kind, version, content) in &tail {
        if kind != "delta" || *version != base_version {
            return Err(Error::msg(format!(
                "Document {id} crosses a stored version boundary without a base"
            )));
        }
        let ops = ops_from_json(&parse_json::<Value>(content)?)?;
        value = apply(Some(value), &ops)?;
    }
    let Value::Object(value) = value else {
        return Err(Error::msg(format!("Document {id} does not hold an object")));
    };
    Ok(Some(StoredDocument {
        record,
        version: base_version as u32,
        value,
        deltas_since_base: tail.len(),
    }))
}

// ─── commit ───────────────────────────────────────────────────────────────────────────────────

fn check_global_ids(
    conn: &Connection,
    schema: &SqliteSchema,
    writes: &[StorageWrite],
) -> Result<()> {
    let mut claimed: HashMap<u64, TableName> = HashMap::new();
    let mut statement = conn.prepare_cached(&format!(
        "SELECT record_type FROM {} WHERE id = ?",
        schema.tables.record_ids
    ))?;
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
        let existing = statement
            .query_row([id as i64], |row| row.get::<_, String>(0))
            .optional()?
            .map(|text| TableName::parse(&text))
            .transpose()?;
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
            if let Some(existing) = existing.filter(|existing| *existing != table) {
                return Err(Error::msg(format!(
                    "ID {id} already belongs to {}",
                    existing.as_str()
                )));
            }
            if earlier.is_some_and(|earlier| earlier != table) {
                return Err(Error::msg(format!(
                    "ID {id} is written as two record types"
                )));
            }
        }
        claimed.insert(id, table);
    }
    Ok(())
}

fn prepare_document_actions(writes: &[StorageWrite]) -> Result<DocumentActions> {
    let mut actions: DocumentActions = Vec::new();
    let mut positions: HashMap<u64, usize> = HashMap::new();
    for write in writes {
        let id = match write {
            StorageWrite::DocumentCreate { record, .. }
            | StorageWrite::DocumentCopy { record, .. } => record.id,
            StorageWrite::DocumentChange { id, .. } | StorageWrite::DocumentRetire { id } => *id,
            _ => continue,
        };
        let position = *positions.entry(id.0).or_insert_with(|| {
            actions.push((id, DocumentAction::default()));
            actions.len() - 1
        });
        let action = &mut actions[position].1;
        let too_many = || Error::msg(format!("Document {id} has more than one content command"));
        match write {
            StorageWrite::DocumentCreate { record, content } => {
                if action.create.is_some() || action.content.is_some() || action.copy.is_some() {
                    return Err(too_many());
                }
                action.create = Some(record.clone());
                action.content = Some(content.clone());
            }
            StorageWrite::DocumentCopy { record, source } => {
                if action.create.is_some() || action.content.is_some() || action.copy.is_some() {
                    return Err(too_many());
                }
                action.create = Some(record.clone());
                action.copy = Some(*source);
            }
            StorageWrite::DocumentChange { content, .. } => {
                if action.content.is_some() || action.copy.is_some() {
                    return Err(too_many());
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

fn read_document_record(
    conn: &Connection,
    schema: &SqliteSchema,
    id: DocumentId,
) -> Result<Option<DocumentRecord>> {
    json_row(
        conn,
        &format!(
            "SELECT record FROM {} WHERE id = ?",
            schema.tables.documents
        ),
        vec![sql_id(id.0)],
    )
}

fn check_document_actions(
    conn: &Connection,
    schema: &SqliteSchema,
    actions: &DocumentActions,
) -> Result<()> {
    let mut live_counts: HashMap<String, i64> = HashMap::new();
    for (id, action) in actions {
        if let Some(copy) = &action.copy {
            if actions.iter().any(|(other, _)| *other == copy.id) {
                return Err(Error::msg(format!(
                    "Document copy {id} source is changed in the copy batch"
                )));
            }
        }
        let existing = read_document_record(conn, schema, *id)?;
        if action.create.is_none() && existing.is_none() {
            return Err(Error::msg(format!("Unknown document: {id}")));
        }
        if action.create.is_some() && existing.is_some() {
            return Err(Error::msg(format!("Document {id} already exists")));
        }
        if existing
            .as_ref()
            .is_some_and(|existing| existing.retired_at.is_some())
        {
            return Err(Error::msg(format!("Document {id} is retired")));
        }
        if let Some(DocumentContent::Delta { version, .. }) = &action.content {
            let previous: Option<i64> = conn
                .prepare_cached(&format!(
                    "SELECT version FROM {} WHERE document_id = ? ORDER BY seq DESC LIMIT 1",
                    schema.tables.document_revisions
                ))?
                .query_row([id.0 as i64], |row| row.get(0))
                .optional()?;
            let Some(previous) = previous else {
                return Err(Error::msg(format!("Document {id} delta has no base")));
            };
            if previous != i64::from(*version) {
                return Err(Error::msg(format!(
                    "Document {id} version transition requires a base"
                )));
            }
        }
        let address = match (&action.create, &existing) {
            (Some(create), _) => create.address(),
            (None, Some(existing)) => existing.address(),
            (None, None) => unreachable!("checked above"),
        };
        let key = address_key(&address);
        let mut live = match live_counts.get(&key) {
            Some(live) => *live,
            None => i64::from(current_document_id(conn, schema, &address)?.is_some()),
        };
        if action.retire && existing.is_some() {
            live -= 1;
        }
        if action.create.is_some() && !action.retire {
            live += 1;
        }
        live_counts.insert(key, live);
    }
    if live_counts.values().any(|live| *live > 1) {
        return Err(Error::msg(
            "Document address already has a current incarnation",
        ));
    }
    Ok(())
}

fn current_document_id(
    conn: &Connection,
    schema: &SqliteSchema,
    address: &DocumentAddress,
) -> Result<Option<u64>> {
    let parts = address_parts(address);
    let id: Option<i64> = conn
        .prepare_cached(&format!(
            "SELECT id FROM {}
					WHERE kind = ? AND scope_kind = ? AND owner_id = ? AND family = ? AND key_value = ? AND retired_at IS NULL
					LIMIT 1",
            schema.tables.documents
        ))?
        .query_row(
            params![parts.kind, parts.scope_kind, parts.owner_id, parts.family, parts.key_value],
            |row| row.get(0),
        )
        .optional()?;
    Ok(id.map(|id| id as u64))
}

fn claim_id(conn: &Connection, schema: &SqliteSchema, id: u64, table: TableName) -> Result<()> {
    conn.prepare_cached(&format!(
        "INSERT OR IGNORE INTO {} (id, record_type) VALUES (?, ?)",
        schema.tables.record_ids
    ))?
    .execute(params![id as i64, table.as_str()])?;
    Ok(())
}

fn apply_table_write(
    conn: &Connection,
    schema: &SqliteSchema,
    write: &StorageWrite,
    seq: Seq,
) -> Result<()> {
    match write {
        StorageWrite::Conversation { value } => {
            claim_id(conn, schema, value.id.0, TableName::Conversation)?;
            conn.prepare_cached(&format!(
                "INSERT INTO {} (id, owner_conversation_id, owner_task_id, record) VALUES (?, ?, ?, ?)",
                schema.tables.conversations
            ))?
            .execute(params![
                value.id.0 as i64,
                value.owner.map(|owner| owner.conversation_id.0 as i64),
                value.owner.map(|owner| owner.task_id.0 as i64),
                encode_json(value)?
            ])?;
        }
        StorageWrite::Entry { value } => {
            claim_id(conn, schema, value.id.0, TableName::Entry)?;
            conn.prepare_cached(&format!(
                "INSERT INTO {} (id, conversation_id, head, commit_seq, record) VALUES (?, ?, ?, ?, ?)",
                schema.tables.entries
            ))?
            .execute(params![
                value.id.0 as i64,
                value.conversation_id.0 as i64,
                value.head.map(|head| head.0 as i64),
                seq.0 as i64,
                encode_json(value)?
            ])?;
        }
        StorageWrite::Task { value } => {
            claim_id(conn, schema, value.id.0, TableName::Task)?;
            conn.prepare_cached(&format!(
                "INSERT INTO {} (id, conversation_id, kind, status, abort_requested, background, record)
							VALUES (?, ?, ?, ?, ?, ?, ?)
							ON CONFLICT(id) DO UPDATE SET conversation_id = excluded.conversation_id, kind = excluded.kind,
							status = excluded.status, abort_requested = excluded.abort_requested,
							background = excluded.background, record = excluded.record",
                schema.tables.tasks
            ))?
            .execute(params![
                value.id.0 as i64,
                value.conversation_id.0 as i64,
                encode_indexed_string(&value.kind),
                value.state.status().as_str(),
                i64::from(value.abort_requested),
                i64::from(value.background),
                encode_json(value)?
            ])?;
        }
        StorageWrite::Submission { value } => {
            claim_id(conn, schema, value.id.0, TableName::Submission)?;
            conn.prepare_cached(&format!(
                "INSERT INTO {} (id, conversation_id, request_id, status, record) VALUES (?, ?, ?, ?, ?)
							ON CONFLICT(id) DO UPDATE SET conversation_id = excluded.conversation_id,
							request_id = excluded.request_id, status = excluded.status, record = excluded.record",
                schema.tables.submissions
            ))?
            .execute(params![
                value.id.0 as i64,
                value.conversation_id.0 as i64,
                value.request_id.as_deref().map(encode_indexed_string),
                submission_status_text(value.status),
                encode_json(value)?
            ])?;
        }
        StorageWrite::DocumentCreate { .. }
        | StorageWrite::DocumentCopy { .. }
        | StorageWrite::DocumentChange { .. }
        | StorageWrite::DocumentRetire { .. } => {}
    }
    Ok(())
}

fn apply_document_actions(
    conn: &Connection,
    schema: &SqliteSchema,
    actions: &DocumentActions,
    seq: Seq,
) -> Result<()> {
    for (id, action) in actions {
        let mut content = action.content.clone();
        if let Some(copy) = &action.copy {
            let resolved = (|| -> Result<DocumentContent> {
                let stored =
                    materialize_document(conn, schema, copy.id, copy.at)?.ok_or_else(|| {
                        Error::msg(format!("Fork source document {} cannot be read", copy.id))
                    })?;
                let create = action
                    .create
                    .as_ref()
                    .ok_or_else(|| Error::msg("Document copy has no record"))?;
                if !matches!(stored.record.scope, DocumentScope::Conversation { .. })
                    || !matches!(create.scope, DocumentScope::Conversation { .. })
                    || stored.record.kind != create.kind
                    || stored.record.key != create.key
                    || stored.record.history != create.history
                    || stored.record.fork != create.fork
                {
                    return Err(Error::msg(format!(
                        "Fork source document {} does not match the copied record",
                        copy.id
                    )));
                }
                Ok(DocumentContent::Base {
                    version: stored.version,
                    value: stored.value,
                })
            })();
            content = Some(resolved.map_err(|cause| {
                Error::with_cause(format!("Document copy {id} was rejected"), cause)
            })?);
        }
        let mut record: DocumentRecord;
        if let Some(create) = &action.create {
            record = create.stamp(seq, action.retire);
            let parts = address_parts(&create.address());
            claim_id(conn, schema, id.0, TableName::Document)?;
            conn.prepare_cached(&format!(
                "INSERT INTO {}
							(id, kind, family, key_value, scope_kind, owner_id, created_at, retired_at, record)
							VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                schema.tables.documents
            ))?
            .execute(params![
                id.0 as i64,
                parts.kind,
                parts.family,
                parts.key_value,
                parts.scope_kind,
                parts.owner_id,
                seq.0 as i64,
                action.retire.then_some(seq.0 as i64),
                encode_json(&record)?
            ])?;
        } else {
            record = read_document_record(conn, schema, *id)?
                .ok_or_else(|| Error::msg(format!("Unknown document: {id}")))?;
        }

        let revisions = &schema.tables.document_revisions;
        if let Some(content) = &content {
            if content.is_base() && record.is_current_only() {
                conn.prepare_cached(&format!("DELETE FROM {revisions} WHERE document_id = ?"))?
                    .execute([id.0 as i64])?;
            }
            let (kind, encoded) = match content {
                DocumentContent::Base { value, .. } => ("base", encode_json(value)?),
                DocumentContent::Delta { ops, .. } => ("delta", encode_json(&ops_to_json(ops))?),
            };
            conn.prepare_cached(&format!(
                "INSERT INTO {revisions} (document_id, seq, kind, version, content) VALUES (?, ?, ?, ?, ?)"
            ))?
            .execute(params![id.0 as i64, seq.0 as i64, kind, content.version(), encoded])?;
        }

        if action.retire {
            if action.create.is_none() {
                record.retired_at = Some(seq);
                conn.prepare_cached(&format!(
                    "UPDATE {} SET retired_at = ?, record = ? WHERE id = ?",
                    schema.tables.documents
                ))?
                .execute(params![
                    seq.0 as i64,
                    encode_json(&record)?,
                    id.0 as i64
                ])?;
            }
            if record.is_current_only() {
                conn.prepare_cached(&format!("DELETE FROM {revisions} WHERE document_id = ?"))?
                    .execute([id.0 as i64])?;
            }
        }
    }
    Ok(())
}
