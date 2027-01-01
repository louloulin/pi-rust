//! Portable JSONL implementation of the storage contract. Port of `src/storage/jsonl/storage.ts`.
//!
//! Layout: `main.jsonl` holds one commit marker per commit; marker publication is the commit point.
//! Task state that is still live and document content go to `task-<id>.jsonl` / `doc-<id>.jsonl`
//! sidecars that are appended first and confirmed by the marker that references them.
//! Unconfirmed sidecar tails and torn lines are truncated on open. Current-only document sidecars and
//! terminal-task sidecars are reclaimed after the marker is published (best effort, retried on open).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use pi_chord::context::Context;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::fs::{FileError, FileErrorCode, FileKind, JsonlFileSystem, LocalFileSystem};
use crate::error::{Error, Result};
use crate::ids::{DocumentId, Seq, TaskId, MAX_SAFE_INTEGER};
use crate::storage::memory::MemoryStorage;
use crate::types::{
    ConversationId, ConversationQuery, ConversationRecord, Cursor, DocumentAddress,
    DocumentContent, DocumentCreate, DocumentPoint, DocumentQuery, DocumentRecord, DocumentScope,
    EntryId, EntryQuery, EntryRecord, HistoryPolicy, Page, Storage, StorageWrite, StoredDocument,
    StoredEntry, SubmissionId, SubmissionQuery, SubmissionRecord, TaskQuery, TaskRecord,
};

const FORMAT_VERSION: u64 = 1;
const MAIN_FILE: &str = "main.jsonl";
const RECLAIM_SUFFIX: &str = ".reclaim";

/// Options of [`JsonlStorage`].
#[derive(Clone, Copy, Debug, Default)]
pub struct JsonlStorageOptions {
    /// Flush every affected sidecar before appending the main marker. Defaults to false.
    pub fsync: bool,
}

// ─── Persisted shapes ─────────────────────────────────────────────────────────────────────────

/// A main-file write as read back. Variants of `StorageWrite` plus the sidecar references.
#[derive(Deserialize)]
#[serde(tag = "type")]
enum MainOperation {
    #[serde(rename = "conversation")]
    Conversation { value: ConversationRecord },
    #[serde(rename = "entry")]
    Entry { value: EntryRecord },
    #[serde(rename = "submission")]
    Submission { value: SubmissionRecord },
    #[serde(rename = "task")]
    Task { value: TaskRecord },
    #[serde(rename = "document.retire")]
    DocumentRetire { id: DocumentId },
    #[serde(rename = "task.sidecar")]
    TaskSidecar { id: TaskId, ordinal: u64 },
    #[serde(rename = "document.create")]
    DocumentCreate {
        record: DocumentCreate,
        ordinal: u64,
    },
    #[serde(rename = "document.change")]
    DocumentChange { id: DocumentId, ordinal: u64 },
}

/// A main-file write as written. Plain writes serialize through the serde-tagged `StorageWrite`.
#[derive(Serialize)]
#[serde(untagged)]
enum MainOperationOut<'a> {
    Write(&'a StorageWrite),
    TaskSidecar {
        #[serde(rename = "type")]
        kind: &'static str,
        id: TaskId,
        ordinal: u64,
    },
    DocumentCreate {
        #[serde(rename = "type")]
        kind: &'static str,
        record: &'a DocumentCreate,
        ordinal: u64,
    },
    DocumentChange {
        #[serde(rename = "type")]
        kind: &'static str,
        id: DocumentId,
        ordinal: u64,
    },
}

#[derive(Serialize)]
struct MainMarkerOut<'a> {
    format: u64,
    #[serde(rename = "type")]
    kind: &'static str,
    seq: Seq,
    writes: Vec<MainOperationOut<'a>>,
}

struct MainMarker {
    seq: Seq,
    writes: Vec<MainOperation>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
enum SidecarPayload {
    #[serde(rename = "task")]
    Task { value: TaskRecord },
    #[serde(rename = "document")]
    Document {
        id: DocumentId,
        content: DocumentContent,
    },
}

#[derive(Clone, Serialize, Deserialize)]
struct SidecarRecord {
    format: u64,
    #[serde(rename = "type")]
    kind: String,
    seq: u64,
    ordinal: u64,
    payload: SidecarPayload,
}

struct ParsedLine<T> {
    value: T,
    start: usize,
}

struct ParsedFile<T> {
    path: String,
    lines: Vec<ParsedLine<T>>,
}

struct EncodedCommit {
    marker: String,
    sidecars: Vec<(String, String)>,
}

type SidecarKey = (String, u64, u64);

// ─── Helpers ──────────────────────────────────────────────────────────────────────────────────

fn sidecar_file_name(kind: &str, id: u64) -> String {
    format!("{kind}-{id}.jsonl")
}

fn is_canonical_number(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'))
}

fn is_named_like(name: &str, suffix: &str) -> bool {
    let Some(stem) = name.strip_suffix(suffix) else {
        return false;
    };
    stem.strip_prefix("doc-")
        .or_else(|| stem.strip_prefix("task-"))
        .is_some_and(is_canonical_number)
}

fn is_sidecar_file_name(name: &str) -> bool {
    is_named_like(name, ".jsonl")
}

fn is_reclaim_file_name(name: &str) -> bool {
    is_named_like(name, ".jsonl.reclaim")
}

fn is_current_only(record: &DocumentCreate) -> bool {
    !matches!(record.scope, DocumentScope::Conversation { .. })
        || record.history == Some(HistoryPolicy::Latest)
}

fn json_line<T: Serialize>(value: &T) -> Result<String> {
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    Ok(line)
}

fn error_from_file(action: &str, error: FileError) -> Error {
    Error::with_cause(
        format!("JSONL {action} failed: {}", error.message),
        Error::external(error),
    )
}

fn corruption(message: String) -> Error {
    Error::corruption(message)
}

fn corruption_with(message: String, cause: Error) -> Error {
    Error::JsonlCorruption {
        message,
        cause: Some(Arc::new(cause)),
    }
}

fn parse_json(text: &str, description: &str) -> Result<Value> {
    serde_json::from_str::<Value>(text).map_err(|error| {
        corruption_with(
            format!("Malformed complete {description}"),
            Error::external(error),
        )
    })
}

/// `Number.isSafeInteger` for a non-negative JSON number.
fn safe_integer(value: Option<&Value>) -> Option<u64> {
    value
        .and_then(Value::as_u64)
        .filter(|number| *number <= MAX_SAFE_INTEGER)
}

fn object_field<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    value
        .and_then(Value::as_object)
        .and_then(|object| object.get(key))
}

fn is_object(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_object)
}

fn is_terminal(task: Option<&Value>) -> bool {
    object_field(object_field(task, "state"), "status").and_then(Value::as_str) == Some("terminal")
}

fn validate_main_operation(value: &Value, description: &str) -> Result<MainOperation> {
    let kind = value
        .as_object()
        .and_then(|object| object.get("type"))
        .and_then(Value::as_str);
    let Some(kind) = kind else {
        return Err(corruption(format!("Invalid write in {description}")));
    };
    let field = |key: &str| value.get(key);
    match kind {
        "conversation" | "entry" | "submission" => {
            let inner = field("value");
            if !is_object(inner) || safe_integer(object_field(inner, "id")).is_none() {
                return Err(corruption(format!("Invalid {kind} write in {description}")));
            }
        }
        "task" => {
            let inner = field("value");
            if !is_object(inner)
                || safe_integer(object_field(inner, "id")).is_none()
                || !is_object(object_field(inner, "state"))
                || !is_terminal(inner)
            {
                return Err(corruption(format!(
                    "Invalid terminal task write in {description}"
                )));
            }
        }
        "document.retire" => {
            if safe_integer(field("id")).is_none() {
                return Err(corruption(format!(
                    "Invalid document retirement in {description}"
                )));
            }
        }
        "task.sidecar" => {
            if safe_integer(field("id")).is_none() || safe_integer(field("ordinal")).is_none() {
                return Err(corruption(format!(
                    "Invalid task sidecar write in {description}"
                )));
            }
        }
        "document.create" => {
            let record = field("record");
            if !is_object(record)
                || safe_integer(object_field(record, "id")).is_none()
                || safe_integer(field("ordinal")).is_none()
            {
                return Err(corruption(format!(
                    "Invalid document creation in {description}"
                )));
            }
        }
        "document.change" => {
            if safe_integer(field("id")).is_none() || safe_integer(field("ordinal")).is_none() {
                return Err(corruption(format!(
                    "Invalid document change in {description}"
                )));
            }
        }
        _ => return Err(corruption(format!("Unknown write type in {description}"))),
    }
    serde_json::from_value::<MainOperation>(value.clone()).map_err(|error| {
        corruption_with(
            format!("Invalid {kind} write in {description}"),
            Error::external(error),
        )
    })
}

fn parse_main_marker(text: &str, line: usize) -> Result<MainMarker> {
    let description = format!("{MAIN_FILE} line {line}");
    let value = parse_json(text, &description)?;
    let seq = safe_integer(value.get("seq")).filter(|seq| *seq >= 1);
    let writes = value.get("writes").and_then(Value::as_array);
    let valid = value.is_object()
        && value.get("format").and_then(Value::as_u64) == Some(FORMAT_VERSION)
        && value.get("type").and_then(Value::as_str) == Some("commit");
    let (true, Some(seq), Some(writes)) = (valid, seq, writes) else {
        return Err(corruption(format!(
            "Invalid commit marker in {description}"
        )));
    };
    let writes = writes
        .iter()
        .map(|write| validate_main_operation(write, &description))
        .collect::<Result<Vec<_>>>()?;
    Ok(MainMarker {
        seq: Seq(seq),
        writes,
    })
}

fn validate_document_content(value: Option<&Value>, description: &str) -> Result<()> {
    let invalid = || corruption(format!("Invalid document content in {description}"));
    let Some(object) = value.and_then(Value::as_object) else {
        return Err(invalid());
    };
    if !safe_integer(object.get("version")).is_some_and(|version| version >= 1) {
        return Err(invalid());
    }
    match object.get("kind").and_then(Value::as_str) {
        Some("base") if object.get("value").is_some_and(Value::is_object) => Ok(()),
        Some("delta") if object.get("ops").is_some_and(Value::is_array) => Ok(()),
        _ => Err(invalid()),
    }
}

fn parse_sidecar_record(text: &str, file: &str, line: usize) -> Result<SidecarRecord> {
    let description = format!("{file} line {line}");
    let value = parse_json(text, &description)?;
    let payload = value.get("payload");
    let payload_kind = object_field(Some(&value), "payload")
        .and_then(|payload| payload.get("type"))
        .and_then(Value::as_str);
    let valid = value.is_object()
        && value.get("format").and_then(Value::as_u64) == Some(FORMAT_VERSION)
        && value.get("type").and_then(Value::as_str) == Some("record")
        && safe_integer(value.get("seq")).is_some_and(|seq| seq >= 1)
        && safe_integer(value.get("ordinal")).is_some();
    let (true, Some(payload_kind)) = (valid, payload_kind) else {
        return Err(corruption(format!(
            "Invalid sidecar record in {description}"
        )));
    };
    match payload_kind {
        "task" => {
            let inner = object_field(payload, "value");
            if !is_object(inner)
                || safe_integer(object_field(inner, "id")).is_none()
                || !is_object(object_field(inner, "state"))
                || is_terminal(inner)
            {
                return Err(corruption(format!(
                    "Invalid live task record in {description}"
                )));
            }
        }
        "document" => {
            if safe_integer(object_field(payload, "id")).is_none() {
                return Err(corruption(format!(
                    "Invalid document record in {description}"
                )));
            }
            validate_document_content(object_field(payload, "content"), &description)?;
        }
        _ => {
            return Err(corruption(format!(
                "Unknown sidecar record type in {description}"
            )))
        }
    }
    let is_task = payload_kind == "task";
    let parse_error = |error: serde_json::Error| {
        let message = if is_task {
            format!("Invalid live task record in {description}")
        } else {
            format!("Invalid document content in {description}")
        };
        corruption_with(message, Error::external(error))
    };
    serde_json::from_value::<SidecarRecord>(value).map_err(parse_error)
}

/// Reads and parses a JSONL file, truncating a torn (newline-less) tail first.
async fn read_lines<T>(
    fs: &dyn JsonlFileSystem,
    path: &str,
    name: &str,
    context: &Context,
    parse: &(dyn Fn(&str, usize) -> Result<T> + Sync),
) -> Result<ParsedFile<T>> {
    let bytes = match fs.read_binary_file(path, context).await {
        Ok(bytes) => bytes,
        Err(error) if error.code == FileErrorCode::NotFound => {
            return Ok(ParsedFile {
                path: path.to_owned(),
                lines: Vec::new(),
            })
        }
        Err(error) => return Err(error_from_file(&format!("read of {name}"), error)),
    };
    let mut complete_size = bytes.len();
    if complete_size > 0 && bytes[complete_size - 1] != b'\n' {
        complete_size = bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |index| index + 1);
        fs.truncate_file(path, complete_size as u64, context)
            .await
            .map_err(|error| error_from_file(&format!("torn-line truncation of {name}"), error))?;
    }
    let mut lines = Vec::new();
    let mut start = 0;
    let mut line_number = 1;
    for end in 0..complete_size {
        if bytes[end] != b'\n' {
            continue;
        }
        let text = std::str::from_utf8(&bytes[start..end]).map_err(|error| {
            corruption_with(
                format!("Invalid UTF-8 in complete {name} line {line_number}"),
                Error::external(error),
            )
        })?;
        lines.push(ParsedLine {
            value: parse(text, line_number)?,
            start,
        });
        start = end + 1;
        line_number += 1;
    }
    Ok(ParsedFile {
        path: path.to_owned(),
        lines,
    })
}

/// Insertion-ordered map with replace-in-place on a repeated key (JS `Map.set`).
fn set_entry(entries: &mut Vec<(String, String)>, key: String, value: String) {
    if let Some(entry) = entries.iter_mut().find(|(existing, _)| *existing == key) {
        entry.1 = value;
    } else {
        entries.push((key, value));
    }
}

fn push_unique<T: PartialEq>(items: &mut Vec<T>, item: T) {
    if !items.contains(&item) {
        items.push(item);
    }
}

fn confirm_record<'a>(
    marker_seq: Seq,
    ordinal: u64,
    file: &str,
    files: &'a [(String, ParsedFile<SidecarRecord>)],
    record_by_key: &HashMap<SidecarKey, (usize, usize)>,
    confirmed: &mut HashSet<SidecarKey>,
    optional: bool,
) -> Result<Option<&'a SidecarRecord>> {
    let key = (file.to_owned(), marker_seq.0, ordinal);
    if confirmed.contains(&key) {
        return Err(corruption(
            "Sidecar record is confirmed more than once".to_owned(),
        ));
    }
    let Some(&(file_index, line_index)) = record_by_key.get(&key) else {
        if optional {
            return Ok(None);
        }
        return Err(corruption(format!(
            "Missing confirmed sidecar record {file} at sequence {marker_seq}"
        )));
    };
    confirmed.insert(key);
    Ok(Some(&files[file_index].1.lines[line_index].value))
}

#[derive(Default)]
struct SidecarState {
    current_only_documents: HashSet<DocumentId>,
    live_task_sidecars: HashSet<TaskId>,
}

/// Portable JSONL implementation of the storage contract.
pub struct JsonlStorage {
    fs: Arc<dyn JsonlFileSystem>,
    directory: String,
    main_path: String,
    fsync: bool,
    memory: MemoryStorage,
    sidecar_state: Mutex<SidecarState>,
    closed: AtomicBool,
    poisoned: Mutex<Option<Error>>,
    commit_lock: tokio::sync::Mutex<()>,
}

/// Open or create a JSONL storage directory on the local filesystem.
pub async fn open_local_jsonl_storage(
    directory: &str,
    context: &Context,
    options: JsonlStorageOptions,
) -> Result<JsonlStorage> {
    JsonlStorage::open(
        directory,
        Arc::new(LocalFileSystem::new()),
        context,
        options,
    )
    .await
}

impl JsonlStorage {
    /// Open or create a JSONL storage directory using the supplied filesystem.
    pub async fn open(
        directory: &str,
        fs: Arc<dyn JsonlFileSystem>,
        context: &Context,
        options: JsonlStorageOptions,
    ) -> Result<JsonlStorage> {
        let absolute = fs
            .absolute_path(directory, context)
            .await
            .map_err(|error| error_from_file("path resolution", error))?;
        fs.create_dir_all(&absolute, context)
            .await
            .map_err(|error| error_from_file("directory creation", error))?;
        let main_path = fs
            .join_path(&[&absolute, MAIN_FILE], context)
            .await
            .map_err(|error| error_from_file("path join", error))?;
        let storage = JsonlStorage {
            fs,
            directory: absolute,
            main_path,
            fsync: options.fsync,
            memory: MemoryStorage::new(),
            sidecar_state: Mutex::new(SidecarState::default()),
            closed: AtomicBool::new(false),
            poisoned: Mutex::new(None),
            commit_lock: tokio::sync::Mutex::new(()),
        };
        storage.recover(context).await?;
        Ok(storage)
    }

    fn assert_usable(&self) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(Error::msg("JsonlStorage is closed"));
        }
        if let Some(error) = self.poisoned.lock().as_ref() {
            return Err(error.clone());
        }
        Ok(())
    }

    fn store(&self) -> Result<&MemoryStorage> {
        self.assert_usable()?;
        Ok(&self.memory)
    }

    fn poison(&self, cause: Error) -> Error {
        let mut poisoned = self.poisoned.lock();
        poisoned
            .get_or_insert_with(|| Error::JsonlPoisoned(Arc::new(cause)))
            .clone()
    }

    async fn resolve_file(&self, file: &str, context: &Context) -> Result<String> {
        self.fs
            .join_path(&[&self.directory, file], context)
            .await
            .map_err(|error| error_from_file("path join", error))
    }

    fn encode_commit(&self, seq: Seq, writes: &[StorageWrite]) -> Result<EncodedCommit> {
        fn add_sidecar(
            records: &mut Vec<(String, Vec<SidecarRecord>)>,
            next_ordinal: &mut u64,
            seq: Seq,
            file: String,
            payload: SidecarPayload,
        ) -> u64 {
            let ordinal = *next_ordinal;
            *next_ordinal += 1;
            let record = SidecarRecord {
                format: FORMAT_VERSION,
                kind: "record".to_owned(),
                seq: seq.0,
                ordinal,
                payload,
            };
            if let Some((_, existing)) = records.iter_mut().find(|(name, _)| *name == file) {
                existing.push(record);
            } else {
                records.push((file, vec![record]));
            }
            ordinal
        }

        let mut main_writes = Vec::new();
        let mut records: Vec<(String, Vec<SidecarRecord>)> = Vec::new();
        let mut next_ordinal = 0;
        for write in writes {
            match write {
                StorageWrite::Conversation { .. }
                | StorageWrite::Entry { .. }
                | StorageWrite::Submission { .. }
                | StorageWrite::DocumentRetire { .. } => {
                    main_writes.push(MainOperationOut::Write(write))
                }
                StorageWrite::Task { value } => {
                    if value.state.status() == crate::types::TaskStatus::Terminal {
                        main_writes.push(MainOperationOut::Write(write));
                    } else {
                        let ordinal = add_sidecar(
                            &mut records,
                            &mut next_ordinal,
                            seq,
                            sidecar_file_name("task", value.id.0),
                            SidecarPayload::Task {
                                value: value.clone(),
                            },
                        );
                        main_writes.push(MainOperationOut::TaskSidecar {
                            kind: "task.sidecar",
                            id: value.id,
                            ordinal,
                        });
                    }
                }
                StorageWrite::DocumentCreate { record, content } => {
                    let ordinal = add_sidecar(
                        &mut records,
                        &mut next_ordinal,
                        seq,
                        sidecar_file_name("doc", record.id.0),
                        SidecarPayload::Document {
                            id: record.id,
                            content: content.clone(),
                        },
                    );
                    main_writes.push(MainOperationOut::DocumentCreate {
                        kind: "document.create",
                        record,
                        ordinal,
                    });
                }
                StorageWrite::DocumentChange { id, content } => {
                    let ordinal = add_sidecar(
                        &mut records,
                        &mut next_ordinal,
                        seq,
                        sidecar_file_name("doc", id.0),
                        SidecarPayload::Document {
                            id: *id,
                            content: content.clone(),
                        },
                    );
                    main_writes.push(MainOperationOut::DocumentChange {
                        kind: "document.change",
                        id: *id,
                        ordinal,
                    });
                }
                StorageWrite::DocumentCopy { .. } => {
                    return Err(Error::msg(
                        "A document copy must be resolved before it is encoded",
                    ));
                }
            }
        }
        let mut sidecars = Vec::with_capacity(records.len());
        for (file, file_records) in &records {
            let mut content = String::new();
            for record in file_records {
                content.push_str(&json_line(record)?);
            }
            sidecars.push((file.clone(), content));
        }
        let marker = json_line(&MainMarkerOut {
            format: FORMAT_VERSION,
            kind: "commit",
            seq,
            writes: main_writes,
        })?;
        Ok(EncodedCommit { marker, sidecars })
    }

    fn plan_reclamations(
        &self,
        writes: &[StorageWrite],
        encoded: &EncodedCommit,
    ) -> Vec<(String, String)> {
        let mut created_current_only: Vec<DocumentId> = Vec::new();
        let mut retired: Vec<DocumentId> = Vec::new();
        let mut bases: Vec<DocumentId> = Vec::new();
        let mut final_tasks: Vec<(TaskId, &TaskRecord)> = Vec::new();
        for write in writes {
            match write {
                StorageWrite::DocumentCreate { record, .. } => {
                    if is_current_only(record) {
                        push_unique(&mut created_current_only, record.id);
                    }
                }
                StorageWrite::DocumentChange { id, content } => {
                    if content.is_base() {
                        push_unique(&mut bases, *id);
                    }
                }
                StorageWrite::DocumentRetire { id } => push_unique(&mut retired, *id),
                StorageWrite::Task { value } => {
                    if let Some(entry) = final_tasks.iter_mut().find(|(id, _)| *id == value.id) {
                        entry.1 = value;
                    } else {
                        final_tasks.push((value.id, value));
                    }
                }
                _ => {}
            }
        }

        let state = self.sidecar_state.lock();
        let is_current_only_document = |id: DocumentId| {
            state.current_only_documents.contains(&id) || created_current_only.contains(&id)
        };
        let mut replacements: Vec<(String, String)> = Vec::new();
        for id in &retired {
            if is_current_only_document(*id) {
                set_entry(
                    &mut replacements,
                    sidecar_file_name("doc", id.0),
                    String::new(),
                );
            }
        }
        for id in &bases {
            if !is_current_only_document(*id) || retired.contains(id) {
                continue;
            }
            let file = sidecar_file_name("doc", id.0);
            if let Some((_, content)) = encoded.sidecars.iter().find(|(name, _)| *name == file) {
                set_entry(&mut replacements, file, content.clone());
            }
        }
        for (id, task) in &final_tasks {
            let file = sidecar_file_name("task", id.0);
            if task.state.status() == crate::types::TaskStatus::Terminal
                && (state.live_task_sidecars.contains(id)
                    || encoded.sidecars.iter().any(|(name, _)| *name == file))
            {
                set_entry(&mut replacements, file, String::new());
            }
        }
        replacements
    }

    fn adopt_sidecar_state(&self, writes: &[StorageWrite]) {
        let mut state = self.sidecar_state.lock();
        for write in writes {
            match write {
                StorageWrite::DocumentCreate { record, .. } => {
                    if is_current_only(record) {
                        state.current_only_documents.insert(record.id);
                    }
                }
                StorageWrite::Task { value } => {
                    if value.state.status() == crate::types::TaskStatus::Terminal {
                        state.live_task_sidecars.remove(&value.id);
                    } else {
                        state.live_task_sidecars.insert(value.id);
                    }
                }
                _ => {}
            }
        }
    }

    /// The marker already published this state, so reclamation is retryable best-effort maintenance.
    async fn reclaim_sidecars(&self, replacements: &[(String, String)], context: &Context) {
        if replacements.is_empty() {
            return;
        }
        if self.fsync && self.fs.flush_file(&self.main_path, context).await.is_err() {
            return;
        }
        for (file, content) in replacements {
            self.replace_sidecar(file, content, context).await;
        }
    }

    async fn replace_sidecar(&self, file: &str, content: &str, context: &Context) {
        let Ok(path) = self.fs.join_path(&[&self.directory, file], context).await else {
            return;
        };
        if content.is_empty() {
            let _ = self.fs.remove_force(&path, context).await;
            return;
        }
        let temporary_name = format!("{file}{RECLAIM_SUFFIX}");
        let Ok(temporary) = self
            .fs
            .join_path(&[&self.directory, &temporary_name], context)
            .await
        else {
            return;
        };
        if self
            .fs
            .write_file(&temporary, content.as_bytes(), context)
            .await
            .is_err()
        {
            return;
        }
        if self.fsync && self.fs.flush_file(&temporary, context).await.is_err() {
            return;
        }
        let _ = self.fs.rename_file(&temporary, &path, context).await;
    }

    async fn recover(&self, context: &Context) -> Result<()> {
        let fs = &*self.fs;
        let main = read_lines(fs, &self.main_path, MAIN_FILE, context, &parse_main_marker).await?;
        let mut previous_seq = 0;
        for marker in &main.lines {
            if marker.value.seq.0 <= previous_seq {
                return Err(corruption(format!(
                    "Commit sequence does not strictly increase in {MAIN_FILE}"
                )));
            }
            previous_seq = marker.value.seq.0;
        }

        let listed = fs
            .list_dir(&self.directory, context)
            .await
            .map_err(|error| error_from_file("directory listing", error))?;
        for info in &listed {
            if info.kind == FileKind::File && is_reclaim_file_name(&info.name) {
                let _ = fs.remove_force(&info.path, context).await;
            }
        }
        let mut sidecar_names: Vec<&str> = listed
            .iter()
            .filter(|info| info.kind == FileKind::File && is_sidecar_file_name(&info.name))
            .map(|info| info.name.as_str())
            .collect();
        sidecar_names.sort_unstable();

        let mut files: Vec<(String, ParsedFile<SidecarRecord>)> = Vec::new();
        let mut record_by_key: HashMap<SidecarKey, (usize, usize)> = HashMap::new();
        for file in sidecar_names {
            let path = fs
                .join_path(&[&self.directory, file], context)
                .await
                .map_err(|error| error_from_file("path join", error))?;
            let parse = |text: &str, line: usize| parse_sidecar_record(text, file, line);
            let parsed = read_lines(fs, &path, file, context, &parse).await?;
            let file_index = files.len();
            let mut previous: Option<&SidecarRecord> = None;
            for (line_index, line) in parsed.lines.iter().enumerate() {
                if let Some(previous) = previous {
                    if line.value.seq < previous.seq
                        || (line.value.seq == previous.seq
                            && line.value.ordinal <= previous.ordinal)
                    {
                        return Err(corruption(format!(
                            "Sidecar records are out of order in {file}"
                        )));
                    }
                }
                previous = Some(&line.value);
                record_by_key.insert(
                    (file.to_owned(), line.value.seq, line.value.ordinal),
                    (file_index, line_index),
                );
            }
            files.push((file.to_owned(), parsed));
        }

        let mut current_only_documents: HashSet<DocumentId> = HashSet::new();
        let mut retired_documents: HashSet<DocumentId> = HashSet::new();
        let mut final_task_is_live: HashMap<TaskId, bool> = HashMap::new();
        for line in &main.lines {
            for operation in &line.value.writes {
                match operation {
                    MainOperation::DocumentCreate { record, .. } => {
                        if is_current_only(record) {
                            current_only_documents.insert(record.id);
                        }
                    }
                    MainOperation::DocumentRetire { id } => {
                        retired_documents.insert(*id);
                    }
                    MainOperation::Task { value } => {
                        final_task_is_live.insert(value.id, false);
                    }
                    MainOperation::TaskSidecar { id, .. } => {
                        final_task_is_live.insert(*id, true);
                    }
                    _ => {}
                }
            }
        }
        let retired_current_only: HashSet<DocumentId> = retired_documents
            .intersection(&current_only_documents)
            .copied()
            .collect();

        // Latest confirmed base per current-only document, as (seq, ordinal).
        let mut latest_bases: HashMap<DocumentId, (u64, u64)> = HashMap::new();
        for line in &main.lines {
            let marker = &line.value;
            for operation in &marker.writes {
                let (id, ordinal) = match operation {
                    MainOperation::DocumentCreate { record, ordinal } => (record.id, *ordinal),
                    MainOperation::DocumentChange { id, ordinal } => (*id, *ordinal),
                    _ => continue,
                };
                if !current_only_documents.contains(&id) {
                    continue;
                }
                let key = (sidecar_file_name("doc", id.0), marker.seq.0, ordinal);
                let Some(&(file_index, line_index)) = record_by_key.get(&key) else {
                    continue;
                };
                let record = &files[file_index].1.lines[line_index].value;
                let is_base = matches!(
                    &record.payload,
                    SidecarPayload::Document { id: payload_id, content } if *payload_id == id && content.is_base()
                );
                if !is_base {
                    continue;
                }
                let candidate = (record.seq, record.ordinal);
                match latest_bases.get(&id) {
                    Some(previous) if candidate <= *previous => {}
                    _ => {
                        latest_bases.insert(id, candidate);
                    }
                }
            }
        }

        let is_before_latest_base = |id: DocumentId, seq: u64, ordinal: u64| {
            latest_bases
                .get(&id)
                .is_some_and(|base| seq < base.0 || (seq == base.0 && ordinal < base.1))
        };
        let terminal_tasks: HashSet<TaskId> = final_task_is_live
            .iter()
            .filter(|(_, live)| !**live)
            .map(|(id, _)| *id)
            .collect();
        let mut confirmed: HashSet<SidecarKey> = HashSet::new();
        for line in main.lines {
            let marker = line.value;
            let mut writes: Vec<StorageWrite> = Vec::new();
            for operation in marker.writes {
                match operation {
                    MainOperation::Conversation { value } => {
                        writes.push(StorageWrite::Conversation { value })
                    }
                    MainOperation::Entry { value } => writes.push(StorageWrite::Entry { value }),
                    MainOperation::Submission { value } => {
                        writes.push(StorageWrite::Submission { value })
                    }
                    MainOperation::Task { value } => writes.push(StorageWrite::Task { value }),
                    MainOperation::DocumentRetire { id } => {
                        writes.push(StorageWrite::DocumentRetire { id })
                    }
                    MainOperation::TaskSidecar { id, ordinal } => {
                        let optional = terminal_tasks.contains(&id);
                        let record = confirm_record(
                            marker.seq,
                            ordinal,
                            &sidecar_file_name("task", id.0),
                            &files,
                            &record_by_key,
                            &mut confirmed,
                            optional,
                        )?;
                        if let Some(record) = record {
                            let SidecarPayload::Task { value } = &record.payload else {
                                return Err(corruption(format!(
                                    "Confirmed task sidecar data does not match commit {}",
                                    marker.seq
                                )));
                            };
                            if value.id != id {
                                return Err(corruption(format!(
                                    "Confirmed task sidecar data does not match commit {}",
                                    marker.seq
                                )));
                            }
                            if !optional {
                                writes.push(StorageWrite::Task {
                                    value: value.clone(),
                                });
                            }
                        }
                    }
                    MainOperation::DocumentCreate { .. } | MainOperation::DocumentChange { .. } => {
                        let (id, ordinal, create) = match &operation {
                            MainOperation::DocumentCreate { record, ordinal } => {
                                (record.id, *ordinal, Some(record))
                            }
                            MainOperation::DocumentChange { id, ordinal } => (*id, *ordinal, None),
                            _ => unreachable!("matched above"),
                        };
                        let reclaimed = retired_current_only.contains(&id)
                            || is_before_latest_base(id, marker.seq.0, ordinal);
                        let record = confirm_record(
                            marker.seq,
                            ordinal,
                            &sidecar_file_name("doc", id.0),
                            &files,
                            &record_by_key,
                            &mut confirmed,
                            reclaimed,
                        )?;
                        let mut content: Option<DocumentContent> = None;
                        if let Some(record) = record {
                            match &record.payload {
                                SidecarPayload::Document {
                                    id: payload_id,
                                    content: payload_content,
                                } if *payload_id == id => {
                                    content = Some(payload_content.clone());
                                }
                                _ => {
                                    return Err(corruption(format!(
                                        "Confirmed document sidecar data does not match commit {}",
                                        marker.seq
                                    )))
                                }
                            }
                        }
                        if let Some(record) = create {
                            if content.as_ref().is_some_and(|content| !content.is_base()) {
                                return Err(corruption(format!(
                                    "Document creation lacks a confirmed base in commit {}",
                                    marker.seq
                                )));
                            }
                            let content = match content {
                                Some(content) if !reclaimed => content,
                                _ => DocumentContent::Base {
                                    version: 1,
                                    value: serde_json::Map::new(),
                                },
                            };
                            writes.push(StorageWrite::DocumentCreate {
                                record: record.clone(),
                                content,
                            });
                        } else if let (false, Some(content)) = (reclaimed, content) {
                            writes.push(StorageWrite::DocumentChange { id, content });
                        }
                    }
                }
            }
            let prepared = self
                .memory
                .prepare_commit(&writes, Some(marker.seq))
                .map_err(|error| {
                    corruption_with(
                        format!("Invalid committed state at sequence {}", marker.seq),
                        error,
                    )
                })?;
            self.memory.apply(prepared);
        }

        let mut reclamations: Vec<(String, String)> = Vec::new();
        for (file, parsed) in &files {
            let mut unconfirmed_at: Option<usize> = None;
            let is_confirmed = |line: &ParsedLine<SidecarRecord>| {
                confirmed.contains(&(file.clone(), line.value.seq, line.value.ordinal))
            };
            for line in &parsed.lines {
                if is_confirmed(line) {
                    if unconfirmed_at.is_some() {
                        return Err(corruption(format!(
                            "Confirmed record follows an unconfirmed tail in {file}"
                        )));
                    }
                } else if unconfirmed_at.is_none() {
                    unconfirmed_at = Some(line.start);
                }
            }
            if let Some(start) = unconfirmed_at {
                fs.truncate_file(&parsed.path, start as u64, context)
                    .await
                    .map_err(|error| {
                        error_from_file(&format!("tail truncation of {file}"), error)
                    })?;
            }

            let numeric_id: u64 = file
                .split_once('-')
                .and_then(|(_, rest)| rest.strip_suffix(".jsonl"))
                .and_then(|digits| digits.parse().ok())
                .filter(|id| *id <= MAX_SAFE_INTEGER)
                .ok_or_else(|| corruption(format!("Invalid sidecar file name {file}")))?;
            let confirmed_lines: Vec<&ParsedLine<SidecarRecord>> = parsed
                .lines
                .iter()
                .filter(|line| is_confirmed(line))
                .collect();
            let mut retained: Option<Vec<&ParsedLine<SidecarRecord>>> = None;
            if file.starts_with("task-") && terminal_tasks.contains(&TaskId(numeric_id)) {
                retained = Some(Vec::new());
            } else if file.starts_with("doc-") {
                let document_id = DocumentId(numeric_id);
                if retired_current_only.contains(&document_id) {
                    retained = Some(Vec::new());
                } else if latest_bases.contains_key(&document_id) {
                    retained = Some(
                        confirmed_lines
                            .iter()
                            .copied()
                            .filter(|line| {
                                !is_before_latest_base(
                                    document_id,
                                    line.value.seq,
                                    line.value.ordinal,
                                )
                            })
                            .collect(),
                    );
                }
            }
            if let Some(retained) = retained {
                if retained.len() < confirmed_lines.len() || retained.is_empty() {
                    let mut content = String::new();
                    for line in retained {
                        content.push_str(&json_line(&line.value)?);
                    }
                    set_entry(&mut reclamations, file.clone(), content);
                }
            }
        }
        self.reclaim_sidecars(&reclamations, context).await;

        let mut state = self.sidecar_state.lock();
        state.current_only_documents.extend(current_only_documents);
        for (id, live) in final_task_is_live {
            if live {
                state.live_task_sidecars.insert(id);
            }
        }
        Ok(())
    }
}

#[async_trait]
impl Storage for JsonlStorage {
    async fn commit(&self, writes: &[StorageWrite], context: &Context) -> Result<Seq> {
        let _serial = self.commit_lock.lock().await;
        self.assert_usable()?;
        let prepared = self.memory.prepare_commit(writes, None)?;
        let encoded = self.encode_commit(prepared.seq, prepared.writes())?;
        let reclamations = self.plan_reclamations(prepared.writes(), &encoded);
        let mut sidecars = Vec::with_capacity(encoded.sidecars.len());
        for (file, content) in &encoded.sidecars {
            sidecars.push((file, content, self.resolve_file(file, context).await?));
        }

        for (file, content, path) in &sidecars {
            if let Err(error) = self.fs.append_file(path, content.as_bytes(), context).await {
                return Err(self.poison(error_from_file(&format!("append to {file}"), error)));
            }
        }
        if self.fsync {
            for (file, _, path) in &sidecars {
                if let Err(error) = self.fs.flush_file(path, context).await {
                    return Err(self.poison(error_from_file(&format!("flush of {file}"), error)));
                }
            }
        }
        if let Err(error) = self
            .fs
            .append_file(&self.main_path, encoded.marker.as_bytes(), context)
            .await
        {
            return Err(self.poison(error_from_file(&format!("append to {MAIN_FILE}"), error)));
        }
        let adopted: Vec<StorageWrite> = prepared.writes().to_vec();
        let seq = self.memory.apply(prepared);
        self.adopt_sidecar_state(&adopted);
        self.reclaim_sidecars(&reclamations, context).await;
        Ok(seq)
    }

    async fn mint_id(&self) -> Result<u64> {
        self.store()?.mint_id().await
    }

    async fn conversation(
        &self,
        id: ConversationId,
        context: &Context,
    ) -> Result<Option<ConversationRecord>> {
        self.store()?.conversation(id, context).await
    }

    async fn scan_conversations(
        &self,
        query: &ConversationQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<ConversationRecord>> {
        self.store()?
            .scan_conversations(query, limit, cursor, context)
            .await
    }

    async fn entry(&self, id: EntryId, context: &Context) -> Result<Option<StoredEntry>> {
        self.store()?.entry(id, context).await
    }

    async fn visible_entry(
        &self,
        conversation_id: ConversationId,
        id: EntryId,
        context: &Context,
    ) -> Result<Option<StoredEntry>> {
        self.store()?
            .visible_entry(conversation_id, id, context)
            .await
    }

    async fn find_latest_head_marker(
        &self,
        conversation_id: ConversationId,
        at_or_before_entry_id: Option<EntryId>,
        context: &Context,
    ) -> Result<Option<EntryRecord>> {
        self.store()?
            .find_latest_head_marker(conversation_id, at_or_before_entry_id, context)
            .await
    }

    async fn scan_entries(
        &self,
        query: &EntryQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<EntryRecord>> {
        self.store()?
            .scan_entries(query, limit, cursor, context)
            .await
    }

    async fn task(&self, id: TaskId, context: &Context) -> Result<Option<TaskRecord>> {
        self.store()?.task(id, context).await
    }

    async fn scan_tasks(
        &self,
        query: &TaskQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<TaskRecord>> {
        self.store()?
            .scan_tasks(query, limit, cursor, context)
            .await
    }

    async fn submission(
        &self,
        id: SubmissionId,
        context: &Context,
    ) -> Result<Option<SubmissionRecord>> {
        self.store()?.submission(id, context).await
    }

    async fn scan_submissions(
        &self,
        query: &SubmissionQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<SubmissionRecord>> {
        self.store()?
            .scan_submissions(query, limit, cursor, context)
            .await
    }

    async fn submission_by_request(
        &self,
        conversation_id: ConversationId,
        request_id: &str,
        context: &Context,
    ) -> Result<Option<SubmissionRecord>> {
        self.store()?
            .submission_by_request(conversation_id, request_id, context)
            .await
    }

    async fn find_document(
        &self,
        address: &DocumentAddress,
        at: DocumentPoint,
        context: &Context,
    ) -> Result<Option<DocumentRecord>> {
        self.store()?.find_document(address, at, context).await
    }

    async fn document(
        &self,
        id: DocumentId,
        at: DocumentPoint,
        context: &Context,
    ) -> Result<Option<StoredDocument>> {
        self.store()?.document(id, at, context).await
    }

    async fn scan_documents(
        &self,
        query: &DocumentQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<DocumentRecord>> {
        self.store()?
            .scan_documents(query, limit, cursor, context)
            .await
    }

    async fn close(&self, context: &Context) -> Result<()> {
        if self.closed.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        self.memory.close(context).await
    }
}
