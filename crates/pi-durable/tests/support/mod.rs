//! Port of `test/session-support.ts`: a memory storage with observable commits, held calls and injected
//! commit failures, plus Session helpers. Shared by the session test files (`mod support;`).
#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use pi_chord::context::{background_context, Context};
use pi_durable::session::{create_session, Session, SessionOptions};
use pi_durable::storage::MemoryStorage;
use pi_durable::types::*;
use pi_durable::{Error, Result};
use tokio::sync::watch;

pub fn ctx() -> &'static Context {
    background_context()
}

/// A gate that holds calls until released and reports when the first held call arrives.
#[derive(Clone)]
pub struct Gate {
    entered: watch::Sender<bool>,
    released: watch::Sender<bool>,
}

impl Gate {
    fn new() -> Gate {
        Gate {
            entered: watch::channel(false).0,
            released: watch::channel(false).0,
        }
    }

    /// Resolves when the first held call arrived.
    pub async fn entered(&self) {
        let mut receiver = self.entered.subscribe();
        let _ = receiver.wait_for(|entered| *entered).await;
    }

    pub fn release(&self) {
        self.released.send_replace(true);
    }

    async fn hold(&self) {
        self.entered.send_replace(true);
        let mut receiver = self.released.subscribe();
        let _ = receiver.wait_for(|released| *released).await;
    }
}

/// Memory storage with observable commits, held calls and injected commit failures.
pub struct ControlledStorage {
    inner: MemoryStorage,
    /// Detached batches for value assertions.
    pub commits: Mutex<Vec<Vec<StorageWrite>>>,
    pub mint_count: AtomicUsize,
    pub document_read_count: AtomicUsize,
    commit_gate: Mutex<Option<Gate>>,
    find_gate: Mutex<Option<Gate>>,
    commit_failure: Mutex<Option<Error>>,
}

impl ControlledStorage {
    pub fn new() -> Arc<Self> {
        Arc::new(ControlledStorage {
            inner: MemoryStorage::new(),
            commits: Mutex::new(Vec::new()),
            mint_count: AtomicUsize::new(0),
            document_read_count: AtomicUsize::new(0),
            commit_gate: Mutex::new(None),
            find_gate: Mutex::new(None),
            commit_failure: Mutex::new(None),
        })
    }

    pub fn commit_count(&self) -> usize {
        self.commits.lock().len()
    }

    pub fn last_commit(&self) -> Vec<StorageWrite> {
        self.commits.lock().last().cloned().expect("a commit")
    }

    pub fn mints(&self) -> usize {
        self.mint_count.load(Ordering::SeqCst)
    }

    pub fn document_reads(&self) -> usize {
        self.document_read_count.load(Ordering::SeqCst)
    }

    pub fn hold_commits(&self) -> Gate {
        let gate = Gate::new();
        *self.commit_gate.lock() = Some(gate.clone());
        gate
    }

    pub fn hold_find_document(&self) -> Gate {
        let gate = Gate::new();
        *self.find_gate.lock() = Some(gate.clone());
        gate
    }

    /// Simulate a crash during the held commit: it never reaches storage, and later commits proceed.
    pub fn crash(&self) {
        *self.commit_gate.lock() = None;
    }

    pub fn fail_next_commit(&self, error: Error) {
        *self.commit_failure.lock() = Some(error);
    }

    /// Reopen after `close()`, keeping every committed record.
    pub fn reopen(&self) {
        self.inner.reopen();
    }

    pub fn memory(&self) -> &MemoryStorage {
        &self.inner
    }
}

#[async_trait]
impl Storage for ControlledStorage {
    async fn commit(&self, writes: &[StorageWrite], context: &Context) -> Result<Seq> {
        self.commits.lock().push(writes.to_vec());
        let gate = self.commit_gate.lock().clone();
        if let Some(gate) = gate {
            gate.hold().await;
        }
        if let Some(failure) = self.commit_failure.lock().take() {
            return Err(failure);
        }
        self.inner.commit(writes, context).await
    }

    async fn mint_id(&self) -> Result<u64> {
        self.mint_count.fetch_add(1, Ordering::SeqCst);
        self.inner.mint_id().await
    }

    async fn conversation(
        &self,
        id: ConversationId,
        context: &Context,
    ) -> Result<Option<ConversationRecord>> {
        self.inner.conversation(id, context).await
    }

    async fn scan_conversations(
        &self,
        query: &ConversationQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<ConversationRecord>> {
        self.inner
            .scan_conversations(query, limit, cursor, context)
            .await
    }

    async fn entry(&self, id: EntryId, context: &Context) -> Result<Option<StoredEntry>> {
        self.inner.entry(id, context).await
    }

    async fn visible_entry(
        &self,
        conversation_id: ConversationId,
        id: EntryId,
        context: &Context,
    ) -> Result<Option<StoredEntry>> {
        self.inner.visible_entry(conversation_id, id, context).await
    }

    async fn find_latest_head_marker(
        &self,
        conversation_id: ConversationId,
        at_or_before_entry_id: Option<EntryId>,
        context: &Context,
    ) -> Result<Option<EntryRecord>> {
        self.inner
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
        self.inner.scan_entries(query, limit, cursor, context).await
    }

    async fn task(&self, id: TaskId, context: &Context) -> Result<Option<TaskRecord>> {
        self.inner.task(id, context).await
    }

    async fn scan_tasks(
        &self,
        query: &TaskQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<TaskRecord>> {
        self.inner.scan_tasks(query, limit, cursor, context).await
    }

    async fn submission(
        &self,
        id: SubmissionId,
        context: &Context,
    ) -> Result<Option<SubmissionRecord>> {
        self.inner.submission(id, context).await
    }

    async fn scan_submissions(
        &self,
        query: &SubmissionQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<SubmissionRecord>> {
        self.inner
            .scan_submissions(query, limit, cursor, context)
            .await
    }

    async fn submission_by_request(
        &self,
        conversation_id: ConversationId,
        request_id: &str,
        context: &Context,
    ) -> Result<Option<SubmissionRecord>> {
        self.inner
            .submission_by_request(conversation_id, request_id, context)
            .await
    }

    async fn find_document(
        &self,
        address: &DocumentAddress,
        at: DocumentPoint,
        context: &Context,
    ) -> Result<Option<DocumentRecord>> {
        let gate = self.find_gate.lock().clone();
        if let Some(gate) = gate {
            gate.hold().await;
        }
        self.inner.find_document(address, at, context).await
    }

    async fn document(
        &self,
        id: DocumentId,
        at: DocumentPoint,
        context: &Context,
    ) -> Result<Option<StoredDocument>> {
        self.document_read_count.fetch_add(1, Ordering::SeqCst);
        self.inner.document(id, at, context).await
    }

    async fn scan_documents(
        &self,
        query: &DocumentQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<DocumentRecord>> {
        self.inner
            .scan_documents(query, limit, cursor, context)
            .await
    }

    async fn close(&self, context: &Context) -> Result<()> {
        self.inner.close(context).await
    }
}

/// Session kernel plus its controlled storage and every committed publication.
pub struct TestSession {
    pub storage: Arc<ControlledStorage>,
    pub session: Session,
    pub publications: Arc<Mutex<Vec<CommitPublication>>>,
}

impl TestSession {
    pub fn last_publication(&self) -> CommitPublication {
        self.publications
            .lock()
            .last()
            .cloned()
            .expect("a publication")
    }
}

pub fn open_test_session() -> TestSession {
    open_test_session_with(SessionOptions {
        // These tests pin the cache's identities and loads, so documents stay as long as the default keeps them.
        document_retention_ms: Some(600_000.0),
        ..Default::default()
    })
}

pub fn open_test_session_with(options: SessionOptions) -> TestSession {
    let storage = ControlledStorage::new();
    let session = create_session(storage.clone(), options);
    let publications = Arc::new(Mutex::new(Vec::new()));
    let sink = publications.clone();
    let _unsubscribe = session
        .subscribe_commits(move |publication, _| sink.lock().push(publication.clone()))
        .expect("subscribe");
    TestSession {
        storage,
        session,
        publications,
    }
}

pub fn document_changes(publication: &CommitPublication) -> Vec<DocumentCommitChange> {
    publication
        .changes
        .iter()
        .filter_map(|change| match change {
            CommitChange::Document(change @ DocumentCommitChange::Document { .. }) => {
                Some(change.clone())
            }
            _ => None,
        })
        .collect()
}

pub fn document_copy_changes(publication: &CommitPublication) -> Vec<DocumentCommitChange> {
    publication
        .changes
        .iter()
        .filter_map(|change| match change {
            CommitChange::Document(change @ DocumentCommitChange::Copy { .. }) => {
                Some(change.clone())
            }
            _ => None,
        })
        .collect()
}

/// Create one conversation and return its ID.
pub async fn create_conversation(session: &Session) -> ConversationId {
    session
        .commit(
            |tx| async move {
                Ok(tx
                    .create_conversation(ConversationOwnership::Ownerless)
                    .await?
                    .id)
            },
            ctx(),
        )
        .await
        .expect("create conversation")
}

/// Resolve after pending tasks ran and a short real-time turn.
pub async fn flush() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(2)).await;
}

/// The error of a failed result.
pub fn err_text<T: std::fmt::Debug>(result: Result<T>) -> String {
    match result {
        Ok(value) => panic!("expected an error, got {value:?}"),
        Err(error) => error.to_string(),
    }
}

#[track_caller]
pub fn expect_err_contains<T: std::fmt::Debug>(result: Result<T>, needle: &str) {
    let text = err_text(result);
    assert!(
        text.contains(needle),
        "expected error containing {needle:?}, got {text:?}"
    );
}

/// Object literal helper.
pub fn obj(value: serde_json::Value) -> JsonObject {
    match value {
        serde_json::Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}

/// A task definition for tests (`defineTask` stand-in): name, version, initial checkpoint.
pub struct TestTask {
    pub name: &'static str,
    pub version: u32,
    pub initial: serde_json::Value,
}

impl TaskSpec for TestTask {
    fn name(&self) -> &str {
        self.name
    }
    fn version(&self) -> u32 {
        self.version
    }
    fn initial(&self, _input: &serde_json::Value) -> Result<serde_json::Value> {
        Ok(self.initial.clone())
    }
}

/// A conversation-owned task record in the given state.
pub fn task_record(
    id: TaskId,
    conversation_id: ConversationId,
    kind: &str,
    input: serde_json::Value,
    state: TaskState,
) -> TaskRecord {
    TaskRecord {
        id,
        conversation_id,
        kind: kind.to_owned(),
        version: 1,
        input,
        owner: None,
        background: false,
        abort_requested: false,
        abort_reason: None,
        abandon_on_restart: None,
        started_at: None,
        ended_at: None,
        state,
        memos: None,
    }
}

pub fn pending(checkpoint: serde_json::Value) -> TaskState {
    TaskState::Pending { checkpoint }
}

pub fn completed(result: serde_json::Value) -> TaskState {
    TaskState::Terminal {
        outcome: TaskOutcome::Completed { result },
    }
}

/// A one-shot signal (`Promise.withResolvers<void>()`).
#[derive(Clone)]
pub struct Deferred {
    sender: Arc<watch::Sender<bool>>,
}

impl Deferred {
    pub fn new() -> Deferred {
        Deferred {
            sender: Arc::new(watch::channel(false).0),
        }
    }

    pub fn resolve(&self) {
        self.sender.send_replace(true);
    }

    pub async fn wait(&self) {
        let mut receiver = self.sender.subscribe();
        let _ = receiver.wait_for(|resolved| *resolved).await;
    }
}
