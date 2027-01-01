//! Shared by `harness_{ownership,cancellation_barrier,lifecycle,storage_failure,scheduler,tasks_more}.rs`: named
//! gates (the TS tests keep global maps; Rust tests run in parallel, so each test owns its gates), spawned waits whose
//! settlement can be observed, a Storage wrapper whose calls a test can fail or hold, and the Session-level task
//! helpers `task-support.ts` provides.
#![allow(dead_code)]

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use pi_chord::context::Context;
use pi_durable::harness::{NextTaskState, Registry};
use pi_durable::ids::{ConversationId, EntryId, SubmissionId, TaskId};
use pi_durable::types::*;
use pi_durable::{Error, Result};
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::support::{flush, ControlledStorage};

/// Named one-shot gates carrying a value.
#[derive(Clone)]
pub struct Gates<T: Clone + Send + Sync + 'static> {
    map: Arc<Mutex<HashMap<String, watch::Sender<Option<T>>>>>,
}

impl<T: Clone + Send + Sync + 'static> Gates<T> {
    pub fn new() -> Self {
        Gates {
            map: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn sender(&self, name: &str) -> watch::Sender<Option<T>> {
        self.map
            .lock()
            .entry(name.to_owned())
            .or_insert_with(|| watch::channel(None).0)
            .clone()
    }

    pub fn open(&self, name: &str, value: T) {
        self.sender(name).send_replace(Some(value));
    }

    pub fn is_open(&self, name: &str) -> bool {
        self.sender(name).borrow().is_some()
    }

    pub async fn wait(&self, name: &str) -> T {
        let mut receiver = self.sender(name).subscribe();
        let seen = receiver
            .wait_for(|value| value.is_some())
            .await
            .expect("gate sender alive");
        seen.clone().expect("gate opened")
    }
}

/// A counter per name.
#[derive(Clone, Default)]
pub struct Counts {
    map: Arc<Mutex<HashMap<String, usize>>>,
}

impl Counts {
    pub fn new() -> Self {
        Counts::default()
    }

    pub fn bump(&self, name: &str) -> usize {
        let mut map = self.map.lock();
        let count = map.entry(name.to_owned()).or_insert(0);
        *count += 1;
        *count
    }

    pub fn get(&self, name: &str) -> usize {
        self.map.lock().get(name).copied().unwrap_or(0)
    }
}

/// Run `future` on the runtime so its settlement can be observed with [`settled`].
pub fn spawn<T: Send + 'static>(future: impl Future<Output = T> + Send + 'static) -> JoinHandle<T> {
    tokio::spawn(future)
}

/// Whether the spawned wait has settled after pending work flushes.
pub async fn settled<T>(handle: &JoinHandle<T>) -> bool {
    flush().await;
    handle.is_finished()
}

/// Poll until the handle finished and return its output; fails after five seconds.
pub async fn join<T>(handle: JoinHandle<T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(5), handle)
        .await
        .expect("operation did not settle in time")
        .expect("operation panicked")
}

/// The error text of a failed result.
pub fn err_of<T>(result: Result<T>) -> Error {
    match result {
        Ok(_) => panic!("expected an error, got a value"),
        Err(error) => error,
    }
}

#[track_caller]
pub fn expect_contains<T>(result: Result<T>, needle: &str) {
    let text = err_of(result).to_string();
    assert!(
        text.contains(needle),
        "expected error containing {needle:?}, got {text:?}"
    );
}

/// The failure a `SessionFailed` wraps.
#[track_caller]
pub fn session_failed_cause(error: &Error) -> String {
    assert!(
        error.is_session_failed(),
        "expected SessionFailed, got {error:?}"
    );
    error
        .cause()
        .expect("SessionFailed has a cause")
        .to_string()
}

/// Terminal state helpers of `task-support.ts`.
pub fn completed_next(result: Value) -> NextTaskState {
    NextTaskState::Terminal {
        outcome: TaskOutcome::Completed { result },
    }
}

pub fn failed_next(message: &str) -> NextTaskState {
    NextTaskState::Terminal {
        outcome: TaskOutcome::Failed {
            error: TaskOutcomeError {
                message: message.to_owned(),
                detail: None,
            },
            result: None,
        },
    }
}

pub fn aborted_next(reason: Option<&str>) -> NextTaskState {
    NextTaskState::aborted(reason.map(str::to_owned))
}

/// The outcome of a terminal record.
#[track_caller]
pub fn outcome_of(record: &TaskRecord) -> TaskOutcome {
    match &record.state {
        TaskState::Terminal { outcome } => outcome.clone(),
        other => panic!("task {} is not terminal: {other:?}", record.id),
    }
}

/// `aborted`/`completed`/`failed`/... of a terminal record.
#[track_caller]
pub fn outcome_status(record: &TaskRecord) -> &'static str {
    match outcome_of(record) {
        TaskOutcome::Completed { .. } => "completed",
        TaskOutcome::Failed { .. } => "failed",
        TaskOutcome::Aborted { .. } => "aborted",
        TaskOutcome::Orphaned { .. } => "orphaned",
        TaskOutcome::Faulted { .. } => "faulted",
    }
}

/// A record with the given state and abort fields, to be written with `tx.set_task`.
pub fn with_abort(
    mut record: TaskRecord,
    abort_requested: bool,
    reason: Option<TaskAbortReason>,
) -> TaskRecord {
    record.abort_requested = abort_requested;
    record.abort_reason = reason;
    record
}

/// Number of installed registry subscriptions.
pub fn subscriptions(registry: &Registry) -> usize {
    registry.subscription_count()
}

/// Calls a [`HookStorage`] consults before delegating. Every method defaults to doing nothing; an `Err` fails the
/// call as a Storage backend would.
#[async_trait]
pub trait Hooks: Send + Sync {
    async fn commit(&self, _writes: &[StorageWrite]) -> Result<()> {
        Ok(())
    }
    async fn task(&self, _id: TaskId) -> Result<()> {
        Ok(())
    }
    async fn conversation(&self, _id: ConversationId) -> Result<()> {
        Ok(())
    }
    async fn scan_entries(&self, _limit: usize, _has_cursor: bool) -> Result<()> {
        Ok(())
    }
    async fn mint_id(&self) -> Result<()> {
        Ok(())
    }
    async fn before_close(&self) {}
    async fn after_close(&self) -> Result<()> {
        Ok(())
    }
}

/// A [`ControlledStorage`] whose calls consult [`Hooks`] first.
pub struct HookStorage {
    pub inner: Arc<ControlledStorage>,
    pub hooks: Arc<dyn Hooks>,
}

impl HookStorage {
    pub fn new(hooks: Arc<dyn Hooks>) -> Arc<HookStorage> {
        Arc::new(HookStorage {
            inner: ControlledStorage::new(),
            hooks,
        })
    }

    /// Wrap an existing storage, so a reopen can keep its records.
    pub fn over(inner: Arc<ControlledStorage>, hooks: Arc<dyn Hooks>) -> Arc<HookStorage> {
        Arc::new(HookStorage { inner, hooks })
    }
}

#[async_trait]
impl Storage for HookStorage {
    async fn commit(&self, writes: &[StorageWrite], context: &Context) -> Result<Seq> {
        self.hooks.commit(writes).await?;
        self.inner.commit(writes, context).await
    }

    async fn mint_id(&self) -> Result<u64> {
        self.hooks.mint_id().await?;
        self.inner.mint_id().await
    }

    async fn conversation(
        &self,
        id: ConversationId,
        context: &Context,
    ) -> Result<Option<ConversationRecord>> {
        self.hooks.conversation(id).await?;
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
        self.hooks.scan_entries(limit, cursor.is_some()).await?;
        self.inner.scan_entries(query, limit, cursor, context).await
    }

    async fn task(&self, id: TaskId, context: &Context) -> Result<Option<TaskRecord>> {
        self.hooks.task(id).await?;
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
        self.inner.find_document(address, at, context).await
    }

    async fn document(
        &self,
        id: DocumentId,
        at: DocumentPoint,
        context: &Context,
    ) -> Result<Option<StoredDocument>> {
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
        self.hooks.before_close().await;
        self.inner.close(context).await?;
        self.hooks.after_close().await
    }
}

/// A hook set that does nothing.
pub struct NoHooks;

#[async_trait]
impl Hooks for NoHooks {}
