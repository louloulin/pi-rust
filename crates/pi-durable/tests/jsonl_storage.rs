//! Port of `test/jsonl-storage.test.ts` (publication, recovery, fault injection) plus byte-level
//! format checks against what the TypeScript implementation writes.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use pi_chord::context::{background_context, Context};
use pi_chord::delta::ops_from_json;
use pi_durable::error::Error;
use pi_durable::ids::{ConversationId, DocumentId, EntryId, Seq, TaskId};
use pi_durable::storage::jsonl::{
    open_local_jsonl_storage, DirEntry, FileError, JsonlFileSystem, JsonlStorage,
    JsonlStorageOptions, LocalFileSystem,
};
use pi_durable::types::{
    DocumentAddress, DocumentPoint, DocumentScope, Storage, StorageWrite, TaskRecord,
};
use serde_json::{json, Value};
use tempfile::TempDir;

fn context() -> &'static Context {
    background_context()
}

// ─── Helpers ──────────────────────────────────────────────────────────────────────────────────

fn w(value: Value) -> StorageWrite {
    serde_json::from_value(value).expect("valid StorageWrite JSON")
}

fn pending_task(id: u64, phase: &str) -> TaskRecord {
    serde_json::from_value(json!({
        "id": id,
        "conversationId": 1,
        "kind": "test.task",
        "version": 1,
        "input": null,
        "state": { "status": "pending", "checkpoint": { "phase": phase } },
        "background": false,
        "abortRequested": false,
    }))
    .unwrap()
}

fn terminal_task(id: u64) -> TaskRecord {
    serde_json::from_value(json!({
        "id": id,
        "conversationId": 1,
        "kind": "test.task",
        "version": 1,
        "input": null,
        "state": { "status": "terminal", "outcome": { "status": "completed", "result": null } },
        "background": false,
        "abortRequested": false,
    }))
    .unwrap()
}

fn task_write(task: &TaskRecord) -> StorageWrite {
    StorageWrite::Task {
        value: task.clone(),
    }
}

fn session_doc(id: u64, kind: &str) -> Value {
    json!({ "id": id, "kind": kind, "scope": { "kind": "session" } })
}

fn create_doc(id: u64, kind: &str, value: Value) -> StorageWrite {
    w(json!({
        "type": "document.create",
        "record": session_doc(id, kind),
        "content": { "kind": "base", "version": 1, "value": value },
    }))
}

fn change_base(id: u64, value: Value) -> StorageWrite {
    w(
        json!({ "type": "document.change", "id": id, "content": { "kind": "base", "version": 1, "value": value } }),
    )
}

fn change_delta(id: u64, ops: Value) -> StorageWrite {
    // Validate the operation tuples through the real codec first.
    ops_from_json(&ops).expect("valid ops");
    w(
        json!({ "type": "document.change", "id": id, "content": { "kind": "delta", "version": 1, "ops": ops } }),
    )
}

fn path_str(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn join(directory: &TempDir, name: &str) -> PathBuf {
    directory.path().join(name)
}

async fn open(directory: &TempDir) -> JsonlStorage {
    open_with(directory, Arc::new(LocalFileSystem::new()), false).await
}

async fn open_with(directory: &TempDir, fs: Arc<dyn JsonlFileSystem>, fsync: bool) -> JsonlStorage {
    JsonlStorage::open(
        &path_str(directory.path()),
        fs,
        context(),
        JsonlStorageOptions { fsync },
    )
    .await
    .expect("open")
}

async fn try_open(directory: &TempDir) -> Result<JsonlStorage, Error> {
    JsonlStorage::open(
        &path_str(directory.path()),
        Arc::new(LocalFileSystem::new()),
        context(),
        JsonlStorageOptions::default(),
    )
    .await
}

async fn commit(storage: &dyn Storage, writes: Vec<StorageWrite>) -> Seq {
    storage.commit(&writes, context()).await.expect("commit")
}

async fn create_root(storage: &dyn Storage) {
    commit(
        storage,
        vec![w(json!({ "type": "conversation", "value": { "id": 1 } }))],
    )
    .await;
}

async fn mint(storage: &dyn Storage) -> u64 {
    storage.mint_id().await.expect("mint")
}

async fn doc_value(storage: &dyn Storage, id: u64) -> Option<Value> {
    storage
        .document(DocumentId(id), DocumentPoint::Current, context())
        .await
        .expect("document read")
        .map(|stored| Value::Object(stored.value))
}

async fn doc_value_at(storage: &dyn Storage, id: u64, seq: Seq) -> Option<Value> {
    storage
        .document(DocumentId(id), DocumentPoint::At(seq), context())
        .await
        .expect("document read")
        .map(|stored| Value::Object(stored.value))
}

fn read_lines(path: &Path) -> Vec<String> {
    let text = fs::read_to_string(path).expect("read");
    if text.is_empty() {
        Vec::new()
    } else {
        text.trim_end().split('\n').map(str::to_owned).collect()
    }
}

fn reclaim_files(directory: &TempDir) -> Vec<String> {
    fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".reclaim"))
        .collect()
}

fn append_bytes(path: &Path, bytes: &[u8]) {
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    file.write_all(bytes).unwrap();
}

async fn expect_open_error(directory: &TempDir, needle: &str) {
    match try_open(directory).await {
        Ok(_) => panic!("open unexpectedly succeeded; wanted error containing {needle:?}"),
        Err(error) => assert!(
            error.to_string().contains(needle),
            "unexpected error: {error}"
        ),
    }
}

fn is_poisoned(error: &Error) -> bool {
    error.to_string().contains("poisoned")
}

// ─── Fault injection ──────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Operation {
    Append,
    Flush,
    Write,
    Rename,
    Remove,
}

impl Operation {
    fn label(self) -> &'static str {
        match self {
            Operation::Append => "append",
            Operation::Flush => "flush",
            Operation::Write => "write",
            Operation::Rename => "rename",
            Operation::Remove => "remove",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Before,
    After,
    Short,
}

#[derive(Clone, Copy, Debug)]
struct Failure {
    operation: Operation,
    call: u32,
    mode: Mode,
}

fn failure(operation: Operation, call: u32, mode: Mode) -> Failure {
    Failure {
        operation,
        call,
        mode,
    }
}

#[derive(Default)]
struct Observed {
    operations: Vec<String>,
    failure: Option<Failure>,
    calls: HashMap<&'static str, u32>,
}

/// Wraps the local filesystem, records operations and injects one failure.
struct InstrumentedFs {
    inner: LocalFileSystem,
    observed: Mutex<Observed>,
}

fn basename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

impl InstrumentedFs {
    fn new() -> Arc<Self> {
        Arc::new(InstrumentedFs {
            inner: LocalFileSystem::new(),
            observed: Mutex::new(Observed::default()),
        })
    }

    fn fail(&self, failure: Failure) {
        let mut observed = self.observed.lock();
        *observed = Observed {
            failure: Some(failure),
            ..Observed::default()
        };
    }

    fn clear(&self) {
        *self.observed.lock() = Observed::default();
    }

    fn operations(&self) -> Vec<String> {
        self.observed.lock().operations.clone()
    }

    /// Records the call and returns the failure to inject, if this call is the chosen one.
    fn begin(&self, operation: Operation, description: String) -> Option<Mode> {
        let mut observed = self.observed.lock();
        observed.operations.push(description);
        let calls = observed.calls.entry(operation.label()).or_insert(0);
        *calls += 1;
        let calls = *calls;
        observed
            .failure
            .filter(|failure| failure.operation == operation && failure.call == calls)
            .map(|failure| failure.mode)
    }
}

fn half(content: &[u8]) -> &[u8] {
    &content[..std::cmp::max(1, content.len() / 2)]
}

#[async_trait]
impl JsonlFileSystem for InstrumentedFs {
    async fn absolute_path(&self, path: &str, context: &Context) -> Result<String, FileError> {
        self.inner.absolute_path(path, context).await
    }

    async fn create_dir_all(&self, path: &str, context: &Context) -> Result<(), FileError> {
        self.inner.create_dir_all(path, context).await
    }

    async fn join_path(&self, parts: &[&str], context: &Context) -> Result<String, FileError> {
        self.inner.join_path(parts, context).await
    }

    async fn append_file(
        &self,
        path: &str,
        content: &[u8],
        context: &Context,
    ) -> Result<(), FileError> {
        match self.begin(Operation::Append, format!("append:{}", basename(path))) {
            None => self.inner.append_file(path, content, context).await,
            Some(Mode::Before) => Err(FileError::other("injected append failure", Some(path))),
            Some(Mode::Short) => {
                self.inner.append_file(path, half(content), context).await?;
                Err(FileError::other("injected short append", Some(path)))
            }
            Some(Mode::After) => {
                self.inner.append_file(path, content, context).await?;
                Err(FileError::other("injected post-append failure", Some(path)))
            }
        }
    }

    async fn flush_file(&self, path: &str, context: &Context) -> Result<(), FileError> {
        match self.begin(Operation::Flush, format!("flush:{}", basename(path))) {
            None => self.inner.flush_file(path, context).await,
            Some(mode) => {
                if mode == Mode::After {
                    self.inner.flush_file(path, context).await?;
                }
                Err(FileError::other("injected flush failure", Some(path)))
            }
        }
    }

    async fn remove_force(&self, path: &str, context: &Context) -> Result<(), FileError> {
        match self.begin(Operation::Remove, format!("remove:{}", basename(path))) {
            None => self.inner.remove_force(path, context).await,
            Some(mode) => {
                if mode == Mode::After {
                    self.inner.remove_force(path, context).await?;
                }
                Err(FileError::other("injected remove failure", Some(path)))
            }
        }
    }

    async fn write_file(
        &self,
        path: &str,
        content: &[u8],
        context: &Context,
    ) -> Result<(), FileError> {
        match self.begin(Operation::Write, format!("write:{}", basename(path))) {
            None => self.inner.write_file(path, content, context).await,
            Some(Mode::Before) => Err(FileError::other("injected write failure", Some(path))),
            Some(Mode::Short) => {
                self.inner.write_file(path, half(content), context).await?;
                Err(FileError::other("injected short write", Some(path)))
            }
            Some(Mode::After) => {
                self.inner.write_file(path, content, context).await?;
                Err(FileError::other("injected post-write failure", Some(path)))
            }
        }
    }

    async fn rename_file(
        &self,
        source: &str,
        destination: &str,
        context: &Context,
    ) -> Result<(), FileError> {
        let description = format!("rename:{}->{}", basename(source), basename(destination));
        match self.begin(Operation::Rename, description) {
            None => self.inner.rename_file(source, destination, context).await,
            Some(mode) => {
                if mode == Mode::After {
                    self.inner.rename_file(source, destination, context).await?;
                }
                Err(FileError::other("injected rename failure", Some(source)))
            }
        }
    }

    async fn list_dir(&self, path: &str, context: &Context) -> Result<Vec<DirEntry>, FileError> {
        self.inner.list_dir(path, context).await
    }

    async fn truncate_file(
        &self,
        path: &str,
        size: u64,
        context: &Context,
    ) -> Result<(), FileError> {
        self.inner.truncate_file(path, size, context).await
    }

    async fn read_binary_file(&self, path: &str, context: &Context) -> Result<Vec<u8>, FileError> {
        self.inner.read_binary_file(path, context).await
    }
}

// ─── Tests ────────────────────────────────────────────────────────────────────────────────────

// TS: opens through the Node adapter
#[tokio::test]
async fn opens_through_the_local_adapter() {
    let directory = TempDir::new().unwrap();
    let storage = open_local_jsonl_storage(
        &path_str(directory.path()),
        context(),
        JsonlStorageOptions::default(),
    )
    .await
    .unwrap();
    create_root(&storage).await;
    let root = storage
        .conversation(ConversationId(1), context())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(serde_json::to_value(&root).unwrap(), json!({ "id": 1 }));
}

// TS: publishes every commit before reclaiming current-only document and terminal-task sidecars
#[tokio::test]
async fn publishes_every_commit_before_reclaiming_current_only_document_and_terminal_task_sidecars()
{
    let directory = TempDir::new().unwrap();
    let storage = open(&directory).await;
    create_root(&storage).await;
    let task_id = mint(&storage).await;
    let document_id = mint(&storage).await;
    commit(&storage, vec![task_write(&pending_task(task_id, "ready"))]).await;
    commit(
        &storage,
        vec![create_doc(
            document_id,
            "test.document",
            json!({ "count": 0 }),
        )],
    )
    .await;
    commit(&storage, vec![change_delta(document_id, json!([]))]).await;
    commit(
        &storage,
        vec![change_base(document_id, json!({ "count": 1 }))],
    )
    .await;
    assert_eq!(
        read_lines(&join(&directory, &format!("task-{task_id}.jsonl"))).len(),
        1
    );
    assert_eq!(
        read_lines(&join(&directory, &format!("doc-{document_id}.jsonl"))).len(),
        1
    );

    commit(
        &storage,
        vec![w(json!({ "type": "document.retire", "id": document_id }))],
    )
    .await;
    commit(&storage, vec![task_write(&terminal_task(task_id))]).await;

    let main = read_lines(&join(&directory, "main.jsonl"));
    assert_eq!(main.len(), 7);
    assert!(!join(&directory, &format!("task-{task_id}.jsonl")).exists());
    assert!(!join(&directory, &format!("doc-{document_id}.jsonl")).exists());
    for line in main {
        let marker: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(marker["type"], "commit");
    }
}

// TS: orders multiple live-task replacements in one sidecar by commit ordinal
#[tokio::test]
async fn orders_multiple_live_task_replacements_in_one_sidecar_by_commit_ordinal() {
    let directory = TempDir::new().unwrap();
    let storage = open(&directory).await;
    create_root(&storage).await;
    let task_id = mint(&storage).await;
    commit(
        &storage,
        vec![
            task_write(&pending_task(task_id, "first")),
            task_write(&pending_task(task_id, "second")),
        ],
    )
    .await;
    assert_eq!(
        read_lines(&join(&directory, &format!("task-{task_id}.jsonl"))).len(),
        2
    );

    let reopened = open(&directory).await;
    assert_eq!(
        reopened.task(TaskId(task_id), context()).await.unwrap(),
        Some(pending_task(task_id, "second"))
    );
}

// TS: removes a complete-plus-torn unconfirmed multi-record sidecar append
#[tokio::test]
async fn removes_a_complete_plus_torn_unconfirmed_multi_record_sidecar_append() {
    let directory = TempDir::new().unwrap();
    let env = InstrumentedFs::new();
    let storage = open_with(&directory, env.clone(), false).await;
    create_root(&storage).await;
    let task_id = mint(&storage).await;
    env.fail(failure(Operation::Append, 1, Mode::Short));
    let error = storage
        .commit(
            &[
                task_write(&pending_task(task_id, "first")),
                task_write(&pending_task(
                    task_id,
                    &format!("second-{}", "x".repeat(512)),
                )),
            ],
            context(),
        )
        .await
        .unwrap_err();
    assert!(is_poisoned(&error), "{error}");
    let sidecar = join(&directory, &format!("task-{task_id}.jsonl"));
    let partial = fs::read(&sidecar).unwrap();
    assert_ne!(*partial.last().unwrap(), b'\n');
    assert_eq!(partial.iter().filter(|byte| **byte == b'\n').count(), 1);

    let reopened = open(&directory).await;
    assert_eq!(
        reopened.task(TaskId(task_id), context()).await.unwrap(),
        None
    );
    assert_eq!(fs::metadata(&sidecar).unwrap().len(), 0);
}

// TS: serializes the complete candidate before I/O and leaves preparation failures usable
// (A BigInt cannot exist in a serde_json value; the equivalent preparation failure here is a
// write memory validation rejects. It must perform no I/O and leave the storage usable.)
#[tokio::test]
async fn serializes_the_complete_candidate_before_io_and_leaves_preparation_failures_usable() {
    let directory = TempDir::new().unwrap();
    let env = InstrumentedFs::new();
    let storage = open_with(&directory, env.clone(), false).await;
    create_root(&storage).await;
    env.clear();
    let id = mint(&storage).await;
    // Id 1 already names the root conversation: ids share one namespace across record kinds.
    let reused_id =
        json!({ "type": "entry", "value": { "id": 1, "conversationId": 1, "kind": "bad" } });
    let result = storage.commit(&[w(reused_id)], context()).await;
    assert!(result.is_err());
    assert_eq!(env.operations(), Vec::<String>::new());
    assert!(storage
        .entry(EntryId(id), context())
        .await
        .unwrap()
        .is_none());
    let good =
        w(json!({ "type": "entry", "value": { "id": id, "conversationId": 1, "kind": "good" } }));
    assert_eq!(commit(&storage, vec![good]).await, Seq(2));
}

// TS: poisons after ${mode} failure at append ${call} and recovers only confirmed state
#[tokio::test]
async fn poisons_after_failure_at_append_and_recovers_only_confirmed_state() {
    let cases = [
        (1, Mode::Before),
        (1, Mode::After),
        (1, Mode::Short),
        (2, Mode::Before),
        (2, Mode::After),
        (3, Mode::Before),
        (3, Mode::Short),
        (3, Mode::After),
    ];
    for (call, mode) in cases {
        let label = format!("append {call} {mode:?}");
        let directory = TempDir::new().unwrap();
        let env = InstrumentedFs::new();
        let storage = open_with(&directory, env.clone(), false).await;
        create_root(&storage).await;
        let first = mint(&storage).await;
        let second = mint(&storage).await;
        env.fail(failure(Operation::Append, call, mode));
        let error = storage
            .commit(
                &[
                    create_doc(first, "first", json!({ "text": "\u{3b1}" })),
                    create_doc(second, "second", json!({ "text": "\u{3b2}" })),
                ],
                context(),
            )
            .await
            .unwrap_err();
        assert!(is_poisoned(&error), "{label}: {error}");
        let read_error = storage
            .document(DocumentId(first), DocumentPoint::Current, context())
            .await
            .unwrap_err();
        assert!(is_poisoned(&read_error), "{label}: {read_error}");

        let reopened = open(&directory).await;
        let marker_survived = call == 3 && mode == Mode::After;
        let (expected_first, expected_second) = if marker_survived {
            (
                Some(json!({ "text": "\u{3b1}" })),
                Some(json!({ "text": "\u{3b2}" })),
            )
        } else {
            (None, None)
        };
        assert_eq!(doc_value(&reopened, first).await, expected_first, "{label}");
        assert_eq!(
            doc_value(&reopened, second).await,
            expected_second,
            "{label}"
        );
    }
}

// TS: poisons after ${mode} failure at flush ${call} and never writes a marker
#[tokio::test]
async fn poisons_after_failure_at_flush_and_never_writes_a_marker() {
    for (call, mode) in [
        (1, Mode::Before),
        (1, Mode::After),
        (2, Mode::Before),
        (2, Mode::After),
    ] {
        let label = format!("flush {call} {mode:?}");
        let directory = TempDir::new().unwrap();
        let env = InstrumentedFs::new();
        let storage = open_with(&directory, env.clone(), true).await;
        create_root(&storage).await;
        let first = mint(&storage).await;
        let second = mint(&storage).await;
        env.fail(failure(Operation::Flush, call, mode));
        let error = storage
            .commit(
                &[
                    create_doc(first, "flush.first", json!({})),
                    create_doc(second, "flush.second", json!({})),
                ],
                context(),
            )
            .await
            .unwrap_err();
        assert!(is_poisoned(&error), "{label}: {error}");
        let reopened = open(&directory).await;
        assert_eq!(doc_value(&reopened, first).await, None, "{label}");
        assert_eq!(doc_value(&reopened, second).await, None, "{label}");
    }
}

// TS: orders publication flushes exactly and flushes main only to authorize reclamation
#[tokio::test]
async fn orders_publication_flushes_exactly_and_flushes_main_only_to_authorize_reclamation() {
    for fsync in [false, true] {
        let directory = TempDir::new().unwrap();
        let env = InstrumentedFs::new();
        let storage = open_with(&directory, env.clone(), fsync).await;
        create_root(&storage).await;
        let first = mint(&storage).await;
        let second = mint(&storage).await;
        env.clear();
        commit(
            &storage,
            vec![
                create_doc(second, "second", json!({})),
                create_doc(first, "first", json!({})),
            ],
        )
        .await;
        let mut expected = vec![
            format!("append:doc-{second}.jsonl"),
            format!("append:doc-{first}.jsonl"),
        ];
        if fsync {
            expected.push(format!("flush:doc-{second}.jsonl"));
            expected.push(format!("flush:doc-{first}.jsonl"));
        }
        expected.push("append:main.jsonl".to_owned());
        assert_eq!(env.operations(), expected, "fsync={fsync}");

        env.clear();
        commit(
            &storage,
            vec![change_base(first, json!({ "checkpoint": true }))],
        )
        .await;
        let mut expected = vec![format!("append:doc-{first}.jsonl")];
        if fsync {
            expected.push(format!("flush:doc-{first}.jsonl"));
        }
        expected.push("append:main.jsonl".to_owned());
        if fsync {
            expected.push("flush:main.jsonl".to_owned());
        }
        expected.push(format!("write:doc-{first}.jsonl.reclaim"));
        if fsync {
            expected.push(format!("flush:doc-{first}.jsonl.reclaim"));
        }
        expected.push(format!(
            "rename:doc-{first}.jsonl.reclaim->doc-{first}.jsonl"
        ));
        assert_eq!(env.operations(), expected, "fsync={fsync}");

        env.clear();
        let entry_id = mint(&storage).await;
        commit(
            &storage,
            vec![w(json!({ "type": "entry", "value": { "id": entry_id, "conversationId": 1, "kind": "main-only" } }))],
        )
        .await;
        assert_eq!(
            env.operations(),
            vec!["append:main.jsonl".to_owned()],
            "fsync={fsync}"
        );

        let task_id = mint(&storage).await;
        commit(&storage, vec![task_write(&pending_task(task_id, "ready"))]).await;
        env.clear();
        commit(&storage, vec![task_write(&terminal_task(task_id))]).await;
        let mut expected = vec!["append:main.jsonl".to_owned()];
        if fsync {
            expected.push("flush:main.jsonl".to_owned());
        }
        expected.push(format!("remove:task-{task_id}.jsonl"));
        assert_eq!(env.operations(), expected, "fsync={fsync}");
    }
}

// TS: recovers a committed base across reclaim ${operation} ${mode}
#[tokio::test]
async fn recovers_a_committed_base_across_reclaim_failures() {
    let cases = [
        (Operation::Write, Mode::Before),
        (Operation::Write, Mode::Short),
        (Operation::Write, Mode::After),
        (Operation::Rename, Mode::Before),
        (Operation::Rename, Mode::After),
    ];
    for (operation, mode) in cases {
        let label = format!("{} {mode:?}", operation.label());
        let directory = TempDir::new().unwrap();
        let env = InstrumentedFs::new();
        let storage = open_with(&directory, env.clone(), false).await;
        create_root(&storage).await;
        let id = mint(&storage).await;
        commit(
            &storage,
            vec![create_doc(id, "test.document", json!({ "count": 0 }))],
        )
        .await;
        commit(
            &storage,
            vec![change_delta(id, json!([["s", ["count"], 1]]))],
        )
        .await;

        env.fail(failure(operation, 1, mode));
        let seq = commit(&storage, vec![change_base(id, json!({ "count": 2 }))]).await;
        assert_eq!(seq, Seq(4), "{label}");
        assert_eq!(
            doc_value(&storage, id).await,
            Some(json!({ "count": 2 })),
            "{label}"
        );
        storage.close(context()).await.unwrap();

        let reopened = open(&directory).await;
        assert_eq!(
            doc_value(&reopened, id).await,
            Some(json!({ "count": 2 })),
            "{label}"
        );
        assert_eq!(
            read_lines(&join(&directory, &format!("doc-{id}.jsonl"))).len(),
            1,
            "{label}"
        );
        assert_eq!(reclaim_files(&directory), Vec::<String>::new(), "{label}");
    }
}

// TS: recovers document-retirement reclamation across remove ${mode}
#[tokio::test]
async fn recovers_document_retirement_reclamation_across_remove_failures() {
    for mode in [Mode::Before, Mode::After] {
        let directory = TempDir::new().unwrap();
        let env = InstrumentedFs::new();
        let storage = open_with(&directory, env.clone(), false).await;
        create_root(&storage).await;
        let task_id = mint(&storage).await;
        let id = mint(&storage).await;
        commit(
            &storage,
            vec![
                task_write(&pending_task(task_id, "ready")),
                w(json!({
                    "type": "document.create",
                    "record": { "id": id, "kind": "task.document", "scope": { "kind": "task", "taskId": task_id } },
                    "content": { "kind": "base", "version": 1, "value": { "count": 1 } },
                })),
            ],
        )
        .await;
        env.fail(failure(Operation::Remove, 1, mode));
        assert_eq!(
            commit(
                &storage,
                vec![w(json!({ "type": "document.retire", "id": id }))]
            )
            .await,
            Seq(3)
        );
        assert_eq!(doc_value(&storage, id).await, None);
        storage.close(context()).await.unwrap();

        let reopened = open(&directory).await;
        assert_eq!(doc_value(&reopened, id).await, None);
        assert_eq!(
            reopened.task(TaskId(task_id), context()).await.unwrap(),
            Some(pending_task(task_id, "ready"))
        );
        assert!(!join(&directory, &format!("doc-{id}.jsonl")).exists());
        assert_eq!(reclaim_files(&directory), Vec::<String>::new());
    }
}

// TS: defers reclamation after authorizing-main flush ${mode} failure
#[tokio::test]
async fn defers_reclamation_after_authorizing_main_flush_failure() {
    for mode in [Mode::Before, Mode::After] {
        let directory = TempDir::new().unwrap();
        let env = InstrumentedFs::new();
        let storage = open_with(&directory, env.clone(), true).await;
        create_root(&storage).await;
        let id = mint(&storage).await;
        commit(
            &storage,
            vec![create_doc(id, "test.document", json!({ "count": 0 }))],
        )
        .await;
        env.fail(failure(Operation::Flush, 2, mode));
        assert_eq!(
            commit(&storage, vec![change_base(id, json!({ "count": 2 }))]).await,
            Seq(3)
        );
        assert_eq!(
            env.operations(),
            vec![
                format!("append:doc-{id}.jsonl"),
                format!("flush:doc-{id}.jsonl"),
                "append:main.jsonl".to_owned(),
                "flush:main.jsonl".to_owned(),
            ]
        );
        assert_eq!(doc_value(&storage, id).await, Some(json!({ "count": 2 })));
        assert_eq!(
            read_lines(&join(&directory, &format!("doc-{id}.jsonl"))).len(),
            2
        );
        storage.close(context()).await.unwrap();

        let recovery_env = InstrumentedFs::new();
        recovery_env.fail(failure(Operation::Flush, 1, mode));
        let deferred = open_with(&directory, recovery_env.clone(), true).await;
        assert_eq!(doc_value(&deferred, id).await, Some(json!({ "count": 2 })));
        assert_eq!(
            recovery_env.operations(),
            vec!["flush:main.jsonl".to_owned()]
        );
        assert_eq!(
            read_lines(&join(&directory, &format!("doc-{id}.jsonl"))).len(),
            2
        );
        deferred.close(context()).await.unwrap();

        let reclaimed = open_with(&directory, Arc::new(LocalFileSystem::new()), true).await;
        assert_eq!(doc_value(&reclaimed, id).await, Some(json!({ "count": 2 })));
        assert_eq!(
            read_lines(&join(&directory, &format!("doc-{id}.jsonl"))).len(),
            1
        );
    }
}

// TS: keeps a committed base usable after reclaim-temp flush ${mode} failure
#[tokio::test]
async fn keeps_a_committed_base_usable_after_reclaim_temp_flush_failure() {
    for mode in [Mode::Before, Mode::After] {
        let directory = TempDir::new().unwrap();
        let env = InstrumentedFs::new();
        let storage = open_with(&directory, env.clone(), true).await;
        create_root(&storage).await;
        let id = mint(&storage).await;
        commit(
            &storage,
            vec![create_doc(id, "test.document", json!({ "count": 0 }))],
        )
        .await;
        env.fail(failure(Operation::Flush, 3, mode));
        assert_eq!(
            commit(&storage, vec![change_base(id, json!({ "count": 2 }))]).await,
            Seq(3)
        );
        env.clear();
        commit(
            &storage,
            vec![change_delta(id, json!([["s", ["count"], 3]]))],
        )
        .await;
        storage.close(context()).await.unwrap();

        let reopened = open_with(&directory, Arc::new(LocalFileSystem::new()), true).await;
        assert_eq!(doc_value(&reopened, id).await, Some(json!({ "count": 3 })));
        assert_eq!(
            read_lines(&join(&directory, &format!("doc-{id}.jsonl"))).len(),
            2
        );
    }
}

// TS: recovers terminal-task reclamation across remove ${mode}
#[tokio::test]
async fn recovers_terminal_task_reclamation_across_remove_failures() {
    for mode in [Mode::Before, Mode::After] {
        let directory = TempDir::new().unwrap();
        let env = InstrumentedFs::new();
        let storage = open_with(&directory, env.clone(), false).await;
        create_root(&storage).await;
        let id = mint(&storage).await;
        commit(&storage, vec![task_write(&pending_task(id, "ready"))]).await;
        env.fail(failure(Operation::Remove, 1, mode));
        assert_eq!(
            commit(&storage, vec![task_write(&terminal_task(id))]).await,
            Seq(3)
        );
        assert_eq!(
            storage.task(TaskId(id), context()).await.unwrap(),
            Some(terminal_task(id))
        );
        storage.close(context()).await.unwrap();

        let reopened = open(&directory).await;
        assert_eq!(
            reopened.task(TaskId(id), context()).await.unwrap(),
            Some(terminal_task(id))
        );
        assert!(!join(&directory, &format!("task-{id}.jsonl")).exists());
        assert_eq!(reclaim_files(&directory), Vec::<String>::new());
    }
}

// TS: appends later deltas to the replacement sidecar after a current-only base
#[tokio::test]
async fn appends_later_deltas_to_the_replacement_sidecar_after_a_current_only_base() {
    let directory = TempDir::new().unwrap();
    let storage = open(&directory).await;
    create_root(&storage).await;
    let id = mint(&storage).await;
    commit(
        &storage,
        vec![create_doc(id, "test.document", json!({ "count": 0 }))],
    )
    .await;
    commit(&storage, vec![change_base(id, json!({ "count": 10 }))]).await;
    commit(
        &storage,
        vec![change_delta(id, json!([["s", ["count"], 11]]))],
    )
    .await;
    assert_eq!(
        read_lines(&join(&directory, &format!("doc-{id}.jsonl"))).len(),
        2
    );
    let reopened = open(&directory).await;
    assert_eq!(doc_value(&reopened, id).await, Some(json!({ "count": 11 })));
}

// TS: never reclaims rewindable document history, including after a base and retirement
#[tokio::test]
async fn never_reclaims_rewindable_document_history_including_after_a_base_and_retirement() {
    let directory = TempDir::new().unwrap();
    let storage = open(&directory).await;
    create_root(&storage).await;
    let id = mint(&storage).await;
    let created_at = commit(
        &storage,
        vec![w(json!({
            "type": "document.create",
            "record": {
                "id": id,
                "kind": "rewindable",
                "scope": { "kind": "conversation", "conversationId": 1 },
                "history": "rewindable",
                "fork": "asOf",
            },
            "content": { "kind": "base", "version": 1, "value": { "count": 0 } },
        }))],
    )
    .await;
    let changed_at = commit(
        &storage,
        vec![change_delta(id, json!([["s", ["count"], 1]]))],
    )
    .await;
    commit(&storage, vec![change_base(id, json!({ "count": 2 }))]).await;
    commit(
        &storage,
        vec![w(json!({ "type": "document.retire", "id": id }))],
    )
    .await;

    let sidecar = join(&directory, &format!("doc-{id}.jsonl"));
    assert_eq!(read_lines(&sidecar).len(), 3);
    let reopened = open(&directory).await;
    let at = |seq: Seq| doc_value_at(&reopened, id, seq);
    assert_eq!(at(created_at).await, Some(json!({ "count": 0 })));
    assert_eq!(at(changed_at).await, Some(json!({ "count": 1 })));
    assert_eq!(doc_value(&reopened, id).await, None);
    assert_eq!(read_lines(&sidecar).len(), 3);
}

// TS: reclaims retired task-, session-, and latest-conversation document sidecars
#[tokio::test]
async fn reclaims_retired_task_session_and_latest_conversation_document_sidecars() {
    let directory = TempDir::new().unwrap();
    let storage = open(&directory).await;
    create_root(&storage).await;
    let task_id = mint(&storage).await;
    let session_id = mint(&storage).await;
    let latest_id = mint(&storage).await;
    let task_document_id = mint(&storage).await;
    let created_at = commit(
        &storage,
        vec![
            task_write(&pending_task(task_id, "ready")),
            create_doc(session_id, "session", json!({})),
            w(json!({
                "type": "document.create",
                "record": {
                    "id": latest_id,
                    "kind": "latest",
                    "scope": { "kind": "conversation", "conversationId": 1 },
                    "history": "latest",
                    "fork": "current",
                },
                "content": { "kind": "base", "version": 1, "value": {} },
            })),
            w(json!({
                "type": "document.create",
                "record": { "id": task_document_id, "kind": "task", "scope": { "kind": "task", "taskId": task_id } },
                "content": { "kind": "base", "version": 1, "value": {} },
            })),
        ],
    )
    .await;
    let retired_at = commit(
        &storage,
        vec![
            w(json!({ "type": "document.retire", "id": session_id })),
            w(json!({ "type": "document.retire", "id": latest_id })),
            w(json!({ "type": "document.retire", "id": task_document_id })),
            task_write(&terminal_task(task_id)),
        ],
    )
    .await;
    for file in [
        format!("doc-{session_id}.jsonl"),
        format!("doc-{latest_id}.jsonl"),
        format!("doc-{task_document_id}.jsonl"),
        format!("task-{task_id}.jsonl"),
    ] {
        assert!(
            !join(&directory, &file).exists(),
            "{file} should be reclaimed"
        );
    }

    let reopened = open(&directory).await;
    assert_eq!(
        reopened.task(TaskId(task_id), context()).await.unwrap(),
        Some(terminal_task(task_id))
    );
    assert_eq!(doc_value(&reopened, session_id).await, None);
    assert_eq!(doc_value(&reopened, latest_id).await, None);
    assert_eq!(doc_value(&reopened, task_document_id).await, None);
    let address = DocumentAddress {
        kind: "session".to_owned(),
        scope: DocumentScope::Session,
        key: None,
    };
    let found = reopened
        .find_document(&address, DocumentPoint::At(created_at), context())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.id, DocumentId(session_id));
    assert_eq!(found.created_at, created_at);
    assert_eq!(found.retired_at, Some(retired_at));
    assert!(reopened
        .find_document(&address, DocumentPoint::At(retired_at), context())
        .await
        .unwrap()
        .is_none());
}

// TS: truncates torn UTF-8 tails at exact byte offsets and reuses the unconfirmed sequence
#[tokio::test]
async fn truncates_torn_utf8_tails_at_exact_byte_offsets_and_reuses_the_unconfirmed_sequence() {
    let directory = TempDir::new().unwrap();
    let storage = open(&directory).await;
    create_root(&storage).await;
    let document_id = mint(&storage).await;
    commit(
        &storage,
        vec![create_doc(
            document_id,
            "test.document",
            json!({ "text": "kept" }),
        )],
    )
    .await;
    let sidecar = join(&directory, &format!("doc-{document_id}.jsonl"));
    let main = join(&directory, "main.jsonl");
    let sidecar_size = fs::metadata(&sidecar).unwrap().len();
    let main_size = fs::metadata(&main).unwrap().len();
    let torn = "{\"text\":\"\u{20ac}".as_bytes();
    append_bytes(&sidecar, &torn[..torn.len() - 1]);
    append_bytes(&main, &torn[..torn.len() - 1]);

    let reopened = open(&directory).await;
    assert_eq!(fs::metadata(&sidecar).unwrap().len(), sidecar_size);
    assert_eq!(fs::metadata(&main).unwrap().len(), main_size);
    assert_eq!(
        commit(&reopened, vec![change_delta(document_id, json!([]))]).await,
        Seq(3)
    );
}

// TS: removes complete unconfirmed sidecar tails without resurrecting terminal tasks
#[tokio::test]
async fn removes_complete_unconfirmed_sidecar_tails_without_resurrecting_terminal_tasks() {
    let directory = TempDir::new().unwrap();
    let storage = open(&directory).await;
    create_root(&storage).await;
    let task_id = mint(&storage).await;
    commit(&storage, vec![task_write(&pending_task(task_id, "ready"))]).await;
    commit(&storage, vec![task_write(&terminal_task(task_id))]).await;
    let sidecar = join(&directory, &format!("task-{task_id}.jsonl"));
    assert!(!sidecar.exists());
    let stale = json!({
        "format": 1,
        "type": "record",
        "seq": 4,
        "ordinal": 0,
        "payload": { "type": "task", "value": pending_task(task_id, "stale") },
    });
    append_bytes(&sidecar, format!("{stale}\n").as_bytes());

    let reopened = open(&directory).await;
    assert!(!sidecar.exists());
    assert_eq!(
        reopened.task(TaskId(task_id), context()).await.unwrap(),
        Some(terminal_task(task_id))
    );
    assert_eq!(commit(&reopened, vec![]).await, Seq(4));
}

// TS: fails open when confirmed sidecar data is missing
#[tokio::test]
async fn fails_open_when_confirmed_sidecar_data_is_missing() {
    let directory = TempDir::new().unwrap();
    let storage = open(&directory).await;
    create_root(&storage).await;
    let document_id = mint(&storage).await;
    commit(
        &storage,
        vec![create_doc(document_id, "test.document", json!({}))],
    )
    .await;
    fs::write(join(&directory, &format!("doc-{document_id}.jsonl")), "").unwrap();
    expect_open_error(&directory, "Missing confirmed sidecar record").await;
}

// TS: rejects a confirmed record after an unconfirmed sidecar record
#[tokio::test]
async fn rejects_a_confirmed_record_after_an_unconfirmed_sidecar_record() {
    let directory = TempDir::new().unwrap();
    let storage = open(&directory).await;
    create_root(&storage).await;
    let document_id = mint(&storage).await;
    commit(
        &storage,
        vec![create_doc(
            document_id,
            "test.document",
            json!({ "count": 0 }),
        )],
    )
    .await;
    commit(
        &storage,
        vec![change_delta(document_id, json!([["s", ["count"], 1]]))],
    )
    .await;
    let path = join(&directory, &format!("doc-{document_id}.jsonl"));
    let lines = read_lines(&path);
    let unconfirmed = json!({
        "format": 1,
        "type": "record",
        "seq": 2,
        "ordinal": 999,
        "payload": { "type": "document", "id": document_id, "content": { "kind": "delta", "version": 1, "ops": [] } },
    });
    fs::write(
        &path,
        format!("{}\n{unconfirmed}\n{}\n", lines[0], lines[1]),
    )
    .unwrap();
    expect_open_error(&directory, "Confirmed record follows an unconfirmed tail").await;
}

// TS: rejects non-increasing main commit sequences
#[tokio::test]
async fn rejects_non_increasing_main_commit_sequences() {
    let directory = TempDir::new().unwrap();
    let storage = open(&directory).await;
    create_root(&storage).await;
    let path = join(&directory, "main.jsonl");
    let content = fs::read(&path).unwrap();
    append_bytes(&path, &content);
    expect_open_error(&directory, "Commit sequence does not strictly increase").await;
}

// TS: rejects structurally invalid confirmed document content
#[tokio::test]
async fn rejects_structurally_invalid_confirmed_document_content() {
    let directory = TempDir::new().unwrap();
    let storage = open(&directory).await;
    create_root(&storage).await;
    let document_id = mint(&storage).await;
    commit(
        &storage,
        vec![create_doc(document_id, "test.document", json!({}))],
    )
    .await;
    let path = join(&directory, &format!("doc-{document_id}.jsonl"));
    let mut record: Value =
        serde_json::from_str(fs::read_to_string(&path).unwrap().trim()).unwrap();
    record["payload"]["content"]
        .as_object_mut()
        .unwrap()
        .remove("value");
    fs::write(&path, format!("{record}\n")).unwrap();
    expect_open_error(&directory, "Invalid document content").await;
}

// TS: rejects malformed complete main and sidecar lines
#[tokio::test]
async fn rejects_malformed_complete_main_and_sidecar_lines() {
    let main_directory = TempDir::new().unwrap();
    let main_storage = open(&main_directory).await;
    create_root(&main_storage).await;
    append_bytes(&join(&main_directory, "main.jsonl"), b"{bad}\n");
    expect_open_error(&main_directory, "Malformed complete main.jsonl").await;

    let sidecar_directory = TempDir::new().unwrap();
    let sidecar_storage = open(&sidecar_directory).await;
    create_root(&sidecar_storage).await;
    fs::write(join(&sidecar_directory, "doc-99.jsonl"), "{bad}\n").unwrap();
    expect_open_error(&sidecar_directory, "Malformed complete doc-99.jsonl").await;
}

// ─── Format compatibility ─────────────────────────────────────────────────────────────────────

// Not in the TS suite: pins the bytes the TypeScript `encodeCommit`/`jsonLine` would write for the
// same commits (`JSON.stringify` of `{format, type, seq, writes}` and of `{format, type, seq,
// ordinal, payload}`, newline terminated, keys in construction order).
#[tokio::test]
async fn writes_the_exact_bytes_of_the_typescript_format() {
    let directory = TempDir::new().unwrap();
    let storage = open(&directory).await;
    create_root(&storage).await;
    commit(
        &storage,
        vec![create_doc(5, "test.document", json!({ "count": 0 }))],
    )
    .await;
    commit(&storage, vec![task_write(&pending_task(7, "ready"))]).await;

    assert_eq!(
        fs::read_to_string(join(&directory, "main.jsonl")).unwrap(),
        concat!(
            "{\"format\":1,\"type\":\"commit\",\"seq\":1,\"writes\":[{\"type\":\"conversation\",\"value\":{\"id\":1}}]}\n",
            "{\"format\":1,\"type\":\"commit\",\"seq\":2,\"writes\":[{\"type\":\"document.create\",",
            "\"record\":{\"id\":5,\"kind\":\"test.document\",\"scope\":{\"kind\":\"session\"}},\"ordinal\":0}]}\n",
            "{\"format\":1,\"type\":\"commit\",\"seq\":3,\"writes\":[{\"type\":\"task.sidecar\",\"id\":7,\"ordinal\":0}]}\n",
        )
    );
    assert_eq!(
        fs::read_to_string(join(&directory, "doc-5.jsonl")).unwrap(),
        concat!(
            "{\"format\":1,\"type\":\"record\",\"seq\":2,\"ordinal\":0,\"payload\":{\"type\":\"document\",\"id\":5,",
            "\"content\":{\"version\":1,\"kind\":\"base\",\"value\":{\"count\":0}}}}\n"
        )
    );
    let task_line = fs::read_to_string(join(&directory, "task-7.jsonl")).unwrap();
    assert!(
        task_line.starts_with(
            "{\"format\":1,\"type\":\"record\",\"seq\":3,\"ordinal\":0,\"payload\":{\"type\":\"task\",\"value\":{\"id\":7,"
        ),
        "{task_line}"
    );
    assert!(task_line.ends_with("}}}\n"), "{task_line}");
}

// Not in the TS suite: a directory written by the TypeScript implementation (hand-written here in
// the exact shape of its output, including a torn tail) opens and reads back.
#[tokio::test]
async fn opens_a_directory_written_in_the_typescript_format() {
    let directory = TempDir::new().unwrap();
    fs::write(
        join(&directory, "main.jsonl"),
        concat!(
            "{\"format\":1,\"type\":\"commit\",\"seq\":1,\"writes\":[{\"type\":\"conversation\",\"value\":{\"id\":1}}]}\n",
            "{\"format\":1,\"type\":\"commit\",\"seq\":4,\"writes\":[{\"type\":\"document.create\",",
            "\"record\":{\"id\":2,\"kind\":\"k\",\"scope\":{\"kind\":\"session\"}},\"ordinal\":0}]}\n",
            "{\"format\":1,\"type\":\"commit\",\"seq\":6,\"writes\":[",
            "{\"type\":\"document.change\",\"id\":2,\"ordinal\":1}]}\n",
            "{\"format\":1,\"type\":\"commit\",\"seq\":9",
        ),
    )
    .unwrap();
    fs::write(
        join(&directory, "doc-2.jsonl"),
        concat!(
            "{\"format\":1,\"type\":\"record\",\"seq\":4,\"ordinal\":0,\"payload\":{\"type\":\"document\",\"id\":2,",
            "\"content\":{\"version\":1,\"kind\":\"base\",\"value\":{\"n\":1}}}}\n",
            "{\"format\":1,\"type\":\"record\",\"seq\":6,\"ordinal\":1,\"payload\":{\"type\":\"document\",\"id\":2,",
            "\"content\":{\"version\":1,\"kind\":\"delta\",\"ops\":[[\"s\",[\"n\"],2]]}}}\n",
        ),
    )
    .unwrap();
    let storage = open(&directory).await;
    assert_eq!(doc_value(&storage, 2).await, Some(json!({ "n": 2 })));
    assert_eq!(commit(&storage, vec![]).await, Seq(7));
    // The torn marker was cut at the last newline.
    assert_eq!(read_lines(&join(&directory, "main.jsonl")).len(), 4);
}
