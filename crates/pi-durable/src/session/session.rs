//! Session kernel: one mutation line, the loaded document tracker cache and committed publication.
//! Port of `src/session/session.ts`.
//!
//! The cache is bounded by use: a document with no watch or document state attached leaves it once it was
//! not read or written for the retention period, and the next access loads it from Storage. Eviction runs as
//! a job on the mutation line, so no transaction ever holds a tracker that leaves.
//!
//! Only committed state is observable. Every commit callback, preparation, Storage settlement, adoption and
//! publication enqueue runs while the line is held; listeners run later.
//!
//! Storage failures are final. Every Storage call goes through one guard: the first error a Storage method
//! returns, other than for a cancelled caller, fails the Session ([`Error::SessionFailed`]), as does a commit
//! it cannot adopt. That call gets the error; every later call and every Storage call still underway gets
//! `SessionFailed`; close listeners run at once, and the Session then closes itself, Storage included, and
//! `closed` settles. Nothing retries: transient errors are the Storage's to retry. Reopening recovers from
//! what was committed.
//!
//! # Concurrency model
//!
//! * The mutation line is a FIFO ticket chain (the Rust form of the JavaScript promise tail): a ticket is
//!   taken *synchronously* when an operation is requested, so operations run in request order whatever the
//!   executor does.
//! * Every line job runs in a spawned tokio task. Once admitted, a job runs to completion even if the caller
//!   drops its future (a commit that reached Storage must be adopted), exactly as a JavaScript promise would.
//! * Callbacks and listeners must be `Send + 'static`; [`Tx`] is a cloneable `Arc` handle for that reason.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures::future::{BoxFuture, FutureExt, Shared};
use parking_lot::Mutex;
use pi_chord::context::{
    await_with_context, background_context, without_abort_signal, AbortError, Context,
};
use pi_chord::delta::Op;
use pi_chord::json::JsonValue;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::{oneshot, watch};

use super::observation::{
    retirement_operations, CommittedWatch, DocumentState, ObservedValue, StateCore, WatchCore,
};
use super::tracker::TrackedDoc;
use super::transaction::{TransactionScope, Tx};
use crate::documents::{
    address_id, check_record_version, check_stored_record_scope, materialize_document,
    resolve_address, DocDefinition, DocOwner, DocToken,
};
use crate::error::{Error, Result};
use crate::ids::{ConversationId, DocumentId, EntryId, Seq, SubmissionId, TaskId};
use crate::types::{
    CommitChange, CommitPublication, ConversationQuery, ConversationRecord, Cursor,
    DocumentAddress, DocumentCommitChange, DocumentPoint, DocumentQuery, DocumentRecord,
    DocumentScope, EntryQuery, EntryRecord, Page, SessionEnd, Storage, StorageWrite,
    StoredDocument, StoredEntry, SubmissionQuery, SubmissionRecord, TaskQuery, TaskRecord,
};

/// Listener of committed publications.
pub type CommitListener = Arc<dyn Fn(&CommitPublication, &Context) + Send + Sync>;

/// Hooks a Harness (or any embedding) attaches to a Session, replacing the TypeScript subclass overrides.
#[async_trait]
pub trait SessionHooks: Send + Sync {
    /// Runs inside every transaction that creates or forks a conversation, after the conversation record is
    /// staged. A plain Session stages nothing; a Harness stages its built-in documents.
    async fn conversation_created(&self, _tx: &Tx, _record: &ConversationRecord) -> Result<()> {
        Ok(())
    }

    /// Runs after close seals admission and before the line closes Storage; must not fail.
    async fn before_close(&self) {}

    /// The Session's failure, and errors of listeners, which never fail what ran them. A plain Session drops them.
    fn report(&self, _error: &Error) {}
}

struct NoHooks;

#[async_trait]
impl SessionHooks for NoHooks {}

/// Options of [`create_session`].
#[derive(Clone, Default)]
pub struct SessionOptions {
    /// Wall clock in milliseconds for task times; default the system clock.
    pub now: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
    /// Idle time before an unobserved cached document is evicted; `f64::INFINITY` keeps documents. Default
    /// ten minutes (see [`set_default_document_retention`]).
    pub document_retention_ms: Option<f64>,
    /// Embedding hooks.
    pub hooks: Option<Arc<dyn SessionHooks>>,
}

/// Open a Session kernel over one storage backend. The first error a Storage method returns fails the
/// Session ([`Error::SessionFailed`]).
pub fn create_session(storage: Arc<dyn Storage>, options: SessionOptions) -> Session {
    Session::new(storage, options)
}

static DEFAULT_RETENTION_BITS: OnceLock<AtomicU64> = OnceLock::new();

fn default_retention_cell() -> &'static AtomicU64 {
    DEFAULT_RETENTION_BITS.get_or_init(|| AtomicU64::new(600_000f64.to_bits()))
}

/// Internal, for tests: the retention of every Session that keeps the default, as a suite run with eviction at once.
pub fn set_default_document_retention(ms: f64) {
    default_retention_cell().store(ms.to_bits(), Ordering::Release);
}

/// A retention as given, when it is a number of milliseconds, `0` or more (`Infinity` keeps documents);
/// otherwise the default.
pub fn document_retention(ms: Option<f64>) -> f64 {
    match ms {
        Some(ms) if ms >= 0.0 => ms,
        _ => f64::from_bits(default_retention_cell().load(Ordering::Acquire)),
    }
}

/// Longest delay one timer waits; a longer retention waits in several steps.
const MAX_TIMER_DELAY_MS: f64 = 2_147_483_647.0;

fn system_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// One committed document incarnation owned by the Session tracker cache.
pub struct LoadedDocument {
    /// Logical address identity.
    pub address_id: String,
    /// The incarnation record.
    pub record: DocumentRecord,
    /// Definition version whose shape the tracked value has; access with another version reloads from Storage.
    pub value_version: u32,
    /// The revision holder.
    pub tracker: Arc<TrackedDoc>,
    counters: Mutex<LoadedCounters>,
}

struct LoadedCounters {
    /// Persisted definition version; older while the tracked value is migrated only in memory.
    stored_version: u32,
    /// Stored deltas after the newest base; advanced by adoption so the next predicate call needs no read.
    deltas_since_base: usize,
}

impl LoadedDocument {
    pub(crate) fn new(
        address_id: String,
        record: DocumentRecord,
        stored_version: u32,
        value_version: u32,
        deltas_since_base: usize,
        tracker: Arc<TrackedDoc>,
    ) -> Self {
        LoadedDocument {
            address_id,
            record,
            value_version,
            tracker,
            counters: Mutex::new(LoadedCounters {
                stored_version,
                deltas_since_base,
            }),
        }
    }

    /// Persisted definition version.
    pub fn stored_version(&self) -> u32 {
        self.counters.lock().stored_version
    }

    pub(crate) fn advance_stored_version(&self, version: u32) {
        let mut counters = self.counters.lock();
        if counters.stored_version < version {
            counters.stored_version = version;
        }
    }

    pub(crate) fn deltas_since_base(&self) -> usize {
        self.counters.lock().deltas_since_base
    }

    pub(crate) fn reset_deltas(&self) {
        self.counters.lock().deltas_since_base = 0;
    }

    pub(crate) fn add_delta(&self) {
        self.counters.lock().deltas_since_base += 1;
    }
}

/// How many documents the cache holds, for tests.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DocumentCacheSizes {
    /// Cached documents.
    pub cached: usize,
    /// Cached documents with no observer attached.
    pub idle: usize,
    /// Pinned incarnations.
    pub attached: usize,
    /// Sweep jobs queued on the line so far.
    pub sweeps: usize,
}

#[derive(Default)]
struct IdleList {
    by_address: HashMap<String, (u64, u64)>,
    order: BTreeMap<u64, String>,
    counter: u64,
}

impl IdleList {
    fn remove(&mut self, address: &str) {
        if let Some((position, _)) = self.by_address.remove(address) {
            self.order.remove(&position);
        }
    }

    fn push_back(&mut self, address: &str, time: u64) {
        self.counter += 1;
        self.by_address
            .insert(address.to_owned(), (self.counter, time));
        self.order.insert(self.counter, address.to_owned());
    }

    fn oldest(&self) -> Option<(&String, u64)> {
        let (_, address) = self.order.iter().next()?;
        Some((address, self.by_address[address].1))
    }

    fn clear(&mut self) {
        self.by_address.clear();
        self.order.clear();
    }
}

struct Sweep {
    id: u64,
    at: f64,
    timer: Option<tokio::task::JoinHandle<()>>,
}

type CloseFuture = Shared<BoxFuture<'static, Result<()>>>;

struct Shared_ {
    documents: HashMap<String, Arc<LoadedDocument>>,
    idle: IdleList,
    attached: HashMap<DocumentId, usize>,
    sweep: Option<Sweep>,
    sweep_ids: u64,
    sweep_jobs: usize,
    timers_unavailable: bool,
    commit_listeners: Vec<(u64, CommitListener)>,
    internal_listeners: Vec<(u64, CommitListener)>,
    close_listeners: Vec<(u64, Arc<dyn Fn() + Send + Sync>)>,
    next_listener: u64,
    closing: Option<CloseFuture>,
    failure: Option<Error>,
}

/// FIFO mutation line: a chain of one-shot release signals.
struct Line {
    tail: Mutex<Option<oneshot::Receiver<()>>>,
}

impl Line {
    /// Take the next position synchronously; await the returned receiver, then run, then drop the sender.
    fn ticket(&self) -> (Option<oneshot::Receiver<()>>, oneshot::Sender<()>) {
        let (done, released) = oneshot::channel();
        let previous = self.tail.lock().replace(released);
        (previous, done)
    }
}

/// Everything the Session shares with its transactions, observers and timers.
pub(crate) struct SessionInner {
    storage: GuardedStorage,
    line: Line,
    shared: Mutex<Shared_>,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    retention_ms: f64,
    hooks: Arc<dyn SessionHooks>,
    failed_tx: watch::Sender<Option<Error>>,
    closed_tx: watch::Sender<Option<SessionEnd>>,
    weak: Weak<SessionInner>,
}

fn join_error(error: tokio::task::JoinError) -> Error {
    Error::msg(format!("Session job did not complete: {error}"))
}

impl SessionInner {
    fn upgrade(&self) -> Arc<SessionInner> {
        self.weak
            .upgrade()
            .expect("a Session job runs while the Session exists")
    }

    /// Take a line position now and run `job` in a spawned task once every earlier job finished.
    fn enqueue<T, F>(self: &Arc<Self>, job: F) -> impl Future<Output = Result<T>> + Send + 'static
    where
        T: Send + 'static,
        F: FnOnce(Arc<SessionInner>) -> BoxFuture<'static, Result<T>> + Send + 'static,
    {
        let (previous, done) = self.line.ticket();
        let inner = self.clone();
        let handle = tokio::spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            let _release = done;
            job(inner).await
        });
        async move { handle.await.map_err(join_error)? }
    }

    pub(crate) fn storage(&self) -> &dyn Storage {
        &self.storage
    }

    pub(crate) fn now(&self) -> u64 {
        (self.clock)()
    }

    pub(crate) fn cached(&self, address: &str) -> Option<Arc<LoadedDocument>> {
        let cached = self.shared.lock().documents.get(address).cloned();
        if cached.is_some() {
            self.upgrade().touch_document(address);
        }
        cached
    }

    pub(crate) fn install(&self, document: Arc<LoadedDocument>) {
        let address = document.address_id.clone();
        self.shared
            .lock()
            .documents
            .insert(address.clone(), document);
        self.upgrade().touch_document(&address);
    }

    pub(crate) fn evict(&self, address: &str, record_id: DocumentId) {
        let matches = self
            .shared
            .lock()
            .documents
            .get(address)
            .is_some_and(|cached| cached.record.id == record_id);
        if matches {
            self.drop_document(address);
        }
    }

    pub(crate) async fn conversation_created(
        &self,
        tx: &Tx,
        record: &ConversationRecord,
    ) -> Result<()> {
        self.hooks.conversation_created(tx, record).await
    }

    fn report(&self, error: &Error) {
        self.hooks.report(error);
    }

    pub(crate) fn failure(&self) -> Option<Error> {
        self.shared.lock().failure.clone()
    }

    pub(crate) fn assert_healthy(&self) -> Result<()> {
        match self.failure() {
            Some(error) => Err(Error::SessionFailed(Arc::new(error))),
            None => Ok(()),
        }
    }

    /// Throw `SessionFailed` when failed, else an error when closing.
    pub(crate) fn assert_usable(&self) -> Result<()> {
        self.assert_healthy()?;
        if self.shared.lock().closing.is_some() {
            return Err(Error::msg("Session is closed"));
        }
        Ok(())
    }

    /// Fail the Session with `error`, the first wins, and report it once.
    pub(crate) fn fail(self: &Arc<Self>, error: Error) {
        {
            let mut shared = self.shared.lock();
            if shared.failure.is_some() {
                return;
            }
            shared.failure = Some(error.clone());
        }
        self.failed_tx
            .send_replace(Some(Error::SessionFailed(Arc::new(error.clone()))));
        // Seal first, so a report handler that calls back finds the Session failed. Closing runs the close
        // listeners synchronously; a failing backend close is the caller's to see, and here nobody waits.
        let close = self.clone().close_future(background_context().clone());
        tokio::spawn(async move {
            let _ = close.await;
        });
        self.report(&error);
    }

    fn close_future(self: Arc<Self>, context: Context) -> CloseFuture {
        let closing = {
            let mut shared = self.shared.lock();
            if let Some(closing) = &shared.closing {
                return closing.clone();
            }
            let cleanup = without_abort_signal(&context);
            let inner = self.clone();
            let pipeline: BoxFuture<'static, Result<()>> = async move {
                // Seal admission before anything else runs, then stop observers; admitted work settles before
                // Storage closes.
                inner.hooks.before_close().await;
                let closing_inner = inner.clone();
                let result = inner
                    .enqueue(move |inner| {
                        async move {
                            {
                                let mut shared = inner.shared.lock();
                                shared.commit_listeners.clear();
                                shared.internal_listeners.clear();
                                shared.documents.clear();
                                shared.idle.clear();
                                shared.attached.clear();
                            }
                            match inner.storage.close(&cleanup).await {
                                Ok(()) => Ok(()),
                                Err(error) => {
                                    // A Storage that cannot close is a failed one; an earlier failure stays the cause.
                                    let first = {
                                        let mut shared = inner.shared.lock();
                                        if shared.failure.is_none() {
                                            shared.failure = Some(error.clone());
                                            true
                                        } else {
                                            false
                                        }
                                    };
                                    if first {
                                        inner.report(&error);
                                    }
                                    Err(error)
                                }
                            }
                        }
                        .boxed()
                    })
                    .await;
                let failure = closing_inner.failure();
                closing_inner.closed_tx.send_replace(Some(match failure {
                    None => SessionEnd::Closed,
                    Some(error) => SessionEnd::Failed(error),
                }));
                result
            }
            .boxed();
            let closing = pipeline.shared();
            shared.closing = Some(closing.clone());
            closing
        };
        // The pipeline progresses whether or not the caller keeps awaiting it.
        let driver = closing.clone();
        tokio::spawn(async move {
            let _ = driver.await;
        });
        self.notify_close();
        closing
    }

    /// Run the close listeners once, each on its own: one that fails is reported, and the rest still run.
    fn notify_close(self: &Arc<Self>) {
        let (listeners, timer) = {
            let mut shared = self.shared.lock();
            let timer = shared.sweep.take().and_then(|sweep| sweep.timer);
            (std::mem::take(&mut shared.close_listeners), timer)
        };
        if let Some(timer) = timer {
            timer.abort();
        }
        for (_, listener) in listeners {
            contained(|| listener(), |error| self.report(&error));
        }
    }

    // ─── document cache ───────────────────────────────────────────────────────────────────────

    fn clock(&self) -> u64 {
        self.now()
    }

    /// Note a use of a cached document: an unattached one becomes the newest idle one, and an eviction is scheduled.
    pub(crate) fn touch_document(self: &Arc<Self>, address: &str) {
        let schedule = {
            let mut shared = self.shared.lock();
            let Some(cached) = shared.documents.get(address) else {
                return;
            };
            if shared.attached.contains_key(&cached.record.id) {
                return;
            }
            let now = self.clock();
            if let Some((_, since)) = shared.idle.by_address.get(address) {
                // A hot document moves to the back at most once per granule, a tenth of the retention up to 1 s: it
                // may then leave up to a granule early, which costs a reload, while a commit-heavy workload skips
                // the reordering.
                if ((now.saturating_sub(*since)) as f64) < (self.retention_ms / 10.0).min(1_000.0) {
                    return;
                }
            }
            shared.idle.remove(address);
            shared.idle.push_back(address, now);
            // A pending sweep for the oldest document comes first unless the retention was shortened since; then it moves up.
            match &shared.sweep {
                None => true,
                Some(sweep) => sweep.at > now as f64 + self.retention_ms,
            }
        };
        if schedule {
            self.schedule_document_sweep();
        }
    }

    fn drop_document(&self, address: &str) {
        let mut shared = self.shared.lock();
        shared.documents.remove(address);
        shared.idle.remove(address);
    }

    /// Schedule the eviction of the oldest idle document: on the line at once when the retention is 0,
    /// otherwise when it expires, by a timer that never keeps the session alive. Where no runtime is
    /// available, none is kept: the end of each commit evicts what expired.
    fn schedule_document_sweep(self: &Arc<Self>) {
        let mut shared = self.shared.lock();
        if shared.closing.is_some() {
            return;
        }
        let Some((_, oldest)) = shared.idle.oldest() else {
            return;
        };
        let at = oldest as f64 + self.retention_ms;
        if at.is_infinite() {
            return;
        }
        if let Some(sweep) = &shared.sweep {
            if sweep.at <= at {
                return;
            }
        }
        if let Some(timer) = shared.sweep.take().and_then(|sweep| sweep.timer) {
            timer.abort();
        }
        shared.sweep_ids += 1;
        let id = shared.sweep_ids;
        let delay = at - self.clock() as f64;
        let handle = tokio::runtime::Handle::try_current();
        if shared.timers_unavailable || handle.is_err() {
            if handle.is_err() {
                shared.timers_unavailable = true;
            }
            shared.sweep = None;
            return;
        }
        let weak = self.weak.clone();
        let timer = tokio::spawn(async move {
            if delay > 0.0 {
                tokio::time::sleep(Duration::from_millis(delay.min(MAX_TIMER_DELAY_MS) as u64))
                    .await;
            }
            let Some(inner) = weak.upgrade() else {
                return;
            };
            inner.shared.lock().sweep_jobs += 1;
            let _ = inner
                .enqueue(move |inner| {
                    async move {
                        {
                            let mut shared = inner.shared.lock();
                            if shared.sweep.as_ref().is_some_and(|sweep| sweep.id == id) {
                                shared.sweep = None;
                            }
                        }
                        if inner.shared.lock().closing.is_none() {
                            inner.sweep_documents();
                        }
                        Ok(())
                    }
                    .boxed()
                })
                .await;
        });
        shared.sweep = Some(Sweep {
            id,
            at,
            timer: Some(timer),
        });
    }

    /// On the line: evict the idle documents whose retention passed, oldest first, then schedule the next eviction.
    pub(crate) fn sweep_documents(self: &Arc<Self>) {
        {
            let mut shared = self.shared.lock();
            let expired = self.clock() as f64 - self.retention_ms;
            loop {
                let Some((address, since)) = shared
                    .idle
                    .oldest()
                    .map(|(address, since)| (address.clone(), since))
                else {
                    break;
                };
                if since as f64 > expired {
                    break;
                }
                shared.documents.remove(&address);
                shared.idle.remove(&address);
            }
        }
        self.schedule_document_sweep();
    }

    /// Pin a cached incarnation for one observer; the returned release unpins it once, idle again after the last.
    fn pin_document(
        self: &Arc<Self>,
        address: &str,
        record_id: DocumentId,
    ) -> Box<dyn FnOnce() + Send> {
        {
            let mut shared = self.shared.lock();
            *shared.attached.entry(record_id).or_insert(0) += 1;
            shared.idle.remove(address);
        }
        let inner = self.clone();
        let address = address.to_owned();
        let pinned = AtomicBool::new(true);
        Box::new(move || {
            if !pinned.swap(false, Ordering::AcqRel) {
                return;
            }
            let touch = {
                let mut shared = inner.shared.lock();
                let count = shared.attached.get(&record_id).copied().unwrap_or(1) - 1;
                if count > 0 {
                    shared.attached.insert(record_id, count);
                    return;
                }
                shared.attached.remove(&record_id);
                shared
                    .documents
                    .get(&address)
                    .is_some_and(|cached| cached.record.id == record_id)
            };
            if touch {
                inner.touch_document(&address);
            }
        })
    }

    pub(crate) async fn load_document(
        self: &Arc<Self>,
        definition: &DocDefinition,
        address_id: &str,
        address: &DocumentAddress,
        context: &Context,
    ) -> Result<Option<Arc<LoadedDocument>>> {
        let cached = self.shared.lock().documents.get(address_id).cloned();
        // A tracker serves only tokens of the version its value was materialized for; others reload from Storage.
        if let Some(cached) = &cached {
            if cached.value_version == definition.version {
                self.touch_document(address_id);
                return Ok(Some(cached.clone()));
            }
        }
        if cached.is_some() {
            self.drop_document(address_id);
        }
        let Some(record) = self
            .storage
            .find_document(address, DocumentPoint::Current, context)
            .await?
        else {
            return Ok(None);
        };
        let stored = self
            .storage
            .document(record.id, DocumentPoint::Current, context)
            .await?
            .ok_or_else(|| {
                Error::msg(format!(
                    "Current document {} ({}) cannot be read",
                    record.id, record.kind
                ))
            })?;
        let value = materialize_document(definition, &stored)?;
        let loaded = Arc::new(LoadedDocument::new(
            address_id.to_owned(),
            stored.record.clone(),
            stored.version,
            definition.version,
            stored.deltas_since_base,
            TrackedDoc::new(value),
        ));
        self.shared
            .lock()
            .documents
            .insert(address_id.to_owned(), loaded.clone());
        self.touch_document(address_id);
        Ok(Some(loaded))
    }

    fn publish(
        &self,
        seq: Seq,
        writes: &[StorageWrite],
        documents: Vec<DocumentCommitChange>,
        context: &Context,
    ) {
        let (internal, external) = {
            let shared = self.shared.lock();
            if shared.commit_listeners.is_empty() && shared.internal_listeners.is_empty() {
                return;
            }
            (
                shared
                    .internal_listeners
                    .iter()
                    .map(|(_, l)| l.clone())
                    .collect::<Vec<_>>(),
                shared
                    .commit_listeners
                    .iter()
                    .map(|(_, l)| l.clone())
                    .collect::<Vec<_>>(),
            )
        };
        let mut changes = Vec::new();
        for write in writes {
            match write {
                StorageWrite::Conversation { value } => {
                    changes.push(CommitChange::Conversation(value.clone()))
                }
                StorageWrite::Entry { value } => changes.push(CommitChange::Entry(value.clone())),
                StorageWrite::Task { value } => changes.push(CommitChange::Task(value.clone())),
                StorageWrite::Submission { value } => {
                    changes.push(CommitChange::Submission(value.clone()))
                }
                _ => {}
            }
        }
        changes.extend(documents.into_iter().map(CommitChange::Document));
        let publication = CommitPublication { seq, changes };
        let inner = self.upgrade();
        // The commit is durable: a failing listener neither fails the commit nor skips the others.
        for listener in internal {
            contained(
                || listener(&publication, context),
                |error| inner.fail(error),
            );
        }
        for listener in external {
            contained(
                || listener(&publication, context),
                |error| self.report(&error),
            );
        }
    }

    async fn run_commit<T, F, Fut>(
        self: Arc<Self>,
        change: F,
        context: Context,
        scope: Option<TransactionScope>,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(Tx) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        self.assert_healthy()?;
        throw_if_aborted(&context)?;
        let tx = Tx::new(self.clone(), context.clone(), scope.unwrap_or_default());
        let result = match change(tx.clone()).await {
            // A callback that caught a failed read must not commit, nor succeed as if it had.
            Ok(result) => self.assert_healthy().map(|_| result),
            Err(error) => Err(error),
        };
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                tx.settle_failure().await;
                self.sweep_documents();
                return Err(error);
            }
        };
        let writes = match tx.settle_success().await {
            Ok(writes) => writes,
            Err(error) => {
                // Settlement aborted every change already.
                self.sweep_documents();
                return Err(error);
            }
        };
        if writes.is_empty() {
            tx.discard();
            self.sweep_documents();
            return Ok(result);
        }
        // Once admitted, caller cancellation does not interrupt Storage settlement.
        let seq = match self
            .storage
            .commit(&writes, &without_abort_signal(&context))
            .await
        {
            Ok(seq) => seq,
            Err(error) => {
                // The guard has failed the Session.
                tx.discard();
                return Err(error);
            }
        };
        let documents = match tx.adopt(seq) {
            Ok(documents) => documents,
            Err(error) => {
                // Storage already committed; a failed adoption leaves memory behind durable state.
                self.fail(error.clone());
                return Err(error);
            }
        };
        for document in &documents {
            let record = match document {
                DocumentCommitChange::Document { record, .. }
                | DocumentCommitChange::Copy { record, .. } => record,
            };
            self.touch_document(&address_id(&record.address()));
        }
        self.publish(seq, &writes, documents, &context);
        self.sweep_documents();
        Ok(result)
    }
}

fn throw_if_aborted(context: &Context) -> Result<()> {
    if let Some(signal) = context.abort_signal() {
        if let Some(reason) = signal.reason() {
            return Err(Error::Aborted(AbortError::new(reason)));
        }
    }
    Ok(())
}

/// Run a host callback that must not fail its caller: an error, or a panic, goes to `on_error`.
pub fn contained<T>(callback: impl FnOnce() -> T, on_error: impl FnOnce(Error)) {
    if let Err(panic) = std::panic::catch_unwind(AssertUnwindSafe(callback)) {
        let message = panic
            .downcast_ref::<&str>()
            .map(|text| (*text).to_owned())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "listener panicked".to_owned());
        on_error(Error::msg(message));
    }
}

// ─── guarded storage ──────────────────────────────────────────────────────────────────────────

/// The Session's Storage behind its failure guard; every component of the Session reads and writes through it.
/// Before a call, a failed Session gets `SessionFailed` without reaching the backend. A call that fails fails the
/// Session and returns the backend's error, unless it is a `StorageRequest` error or a read whose caller's
/// context was aborted: neither says the Storage is broken. `close()` always reaches the backend, so a failed
/// Session still closes it.
struct GuardedStorage {
    storage: Arc<dyn Storage>,
    session: Weak<SessionInner>,
    /// Backend calls underway, also those off the Session line, which close waits for before it closes the backend.
    underway: AtomicUsize,
    drained: tokio::sync::Notify,
    closing: AtomicBool,
}

struct Underway<'a>(&'a GuardedStorage);

impl Drop for Underway<'_> {
    fn drop(&mut self) {
        if self.0.underway.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.drained.notify_waiters();
        }
    }
}

impl GuardedStorage {
    fn assert_healthy(&self) -> Result<()> {
        match self.session.upgrade() {
            Some(session) => session.assert_healthy(),
            None => Ok(()),
        }
    }

    /// Run one backend call under the guard. `read` is a read's context; `commit()` and `mint_id()` pass none,
    /// so nothing exempts their errors: once a batch is admitted, whether it committed is unknown. A call still
    /// underway when another fails the Session ends with `SessionFailed` too, whatever it returns.
    async fn call<T>(
        &self,
        read: Option<&Context>,
        run: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        self.assert_healthy()?;
        if self.closing.load(Ordering::Acquire) {
            return Err(Error::msg("Session is closed"));
        }
        self.underway.fetch_add(1, Ordering::AcqRel);
        let _underway = Underway(self);
        let result = AssertUnwindSafe(run).catch_unwind().await;
        let result = match result {
            Ok(result) => result,
            Err(_) => Err(Error::msg("Storage call panicked")),
        };
        match result {
            Err(error) => {
                self.assert_healthy()?;
                // An invalid read, or one its caller cancelled, says nothing about the Storage; it fails that call only.
                let exempt = read.is_some_and(|context| {
                    error.is_storage_request()
                        || context
                            .abort_signal()
                            .is_some_and(|signal| signal.is_aborted())
                });
                if !exempt {
                    if let Some(session) = self.session.upgrade() {
                        session.fail(error.clone());
                    }
                }
                Err(error)
            }
            Ok(value) => {
                self.assert_healthy()?;
                Ok(value)
            }
        }
    }
}

#[async_trait]
impl Storage for GuardedStorage {
    /// Never exempt, whatever it returns: once admitted, whether a failed batch committed is unknown.
    async fn commit(&self, writes: &[StorageWrite], context: &Context) -> Result<Seq> {
        self.call(None, self.storage.commit(writes, context)).await
    }

    async fn mint_id(&self) -> Result<u64> {
        self.call(None, self.storage.mint_id()).await
    }

    async fn conversation(
        &self,
        id: ConversationId,
        context: &Context,
    ) -> Result<Option<ConversationRecord>> {
        self.call(Some(context), self.storage.conversation(id, context))
            .await
    }

    async fn scan_conversations(
        &self,
        query: &ConversationQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<ConversationRecord>> {
        self.call(
            Some(context),
            self.storage
                .scan_conversations(query, limit, cursor, context),
        )
        .await
    }

    async fn entry(&self, id: EntryId, context: &Context) -> Result<Option<StoredEntry>> {
        self.call(Some(context), self.storage.entry(id, context))
            .await
    }

    async fn visible_entry(
        &self,
        conversation_id: ConversationId,
        id: EntryId,
        context: &Context,
    ) -> Result<Option<StoredEntry>> {
        self.call(
            Some(context),
            self.storage.visible_entry(conversation_id, id, context),
        )
        .await
    }

    async fn find_latest_head_marker(
        &self,
        conversation_id: ConversationId,
        at_or_before_entry_id: Option<EntryId>,
        context: &Context,
    ) -> Result<Option<EntryRecord>> {
        self.call(
            Some(context),
            self.storage
                .find_latest_head_marker(conversation_id, at_or_before_entry_id, context),
        )
        .await
    }

    async fn scan_entries(
        &self,
        query: &EntryQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<EntryRecord>> {
        self.call(
            Some(context),
            self.storage.scan_entries(query, limit, cursor, context),
        )
        .await
    }

    async fn task(&self, id: TaskId, context: &Context) -> Result<Option<TaskRecord>> {
        self.call(Some(context), self.storage.task(id, context))
            .await
    }

    async fn scan_tasks(
        &self,
        query: &TaskQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<TaskRecord>> {
        self.call(
            Some(context),
            self.storage.scan_tasks(query, limit, cursor, context),
        )
        .await
    }

    async fn submission(
        &self,
        id: SubmissionId,
        context: &Context,
    ) -> Result<Option<SubmissionRecord>> {
        self.call(Some(context), self.storage.submission(id, context))
            .await
    }

    async fn scan_submissions(
        &self,
        query: &SubmissionQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<SubmissionRecord>> {
        self.call(
            Some(context),
            self.storage.scan_submissions(query, limit, cursor, context),
        )
        .await
    }

    async fn submission_by_request(
        &self,
        conversation_id: ConversationId,
        request_id: &str,
        context: &Context,
    ) -> Result<Option<SubmissionRecord>> {
        self.call(
            Some(context),
            self.storage
                .submission_by_request(conversation_id, request_id, context),
        )
        .await
    }

    async fn find_document(
        &self,
        address: &DocumentAddress,
        at: DocumentPoint,
        context: &Context,
    ) -> Result<Option<DocumentRecord>> {
        self.call(
            Some(context),
            self.storage.find_document(address, at, context),
        )
        .await
    }

    async fn document(
        &self,
        id: DocumentId,
        at: DocumentPoint,
        context: &Context,
    ) -> Result<Option<StoredDocument>> {
        self.call(Some(context), self.storage.document(id, at, context))
            .await
    }

    async fn scan_documents(
        &self,
        query: &DocumentQuery,
        limit: usize,
        cursor: Option<&Cursor>,
        context: &Context,
    ) -> Result<Page<DocumentRecord>> {
        self.call(
            Some(context),
            self.storage.scan_documents(query, limit, cursor, context),
        )
        .await
    }

    /// Close the backend once every call underway has settled, so none outlives it or fails after `closed`
    /// settles. New calls are refused from here on: a paged read must not start its next page while the backend closes.
    async fn close(&self, context: &Context) -> Result<()> {
        self.closing.store(true, Ordering::Release);
        loop {
            let notified = self.drained.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.underway.load(Ordering::Acquire) == 0 {
                break;
            }
            notified.await;
        }
        self.storage.close(context).await
    }
}

// ─── public Session ───────────────────────────────────────────────────────────────────────────

/// Owner of one mutation line, its records and its tracked documents. Cheap to clone; every clone is the
/// same Session.
#[derive(Clone)]
pub struct Session {
    inner: Arc<SessionInner>,
}

/// Read access to the Session's guarded Storage and document cache for a job running on the mutation line
/// (see [`Session::read_on_line`]).
pub struct LineAccess {
    inner: Arc<SessionInner>,
}

impl LineAccess {
    /// The Session's Storage behind its failure guard.
    pub fn storage(&self) -> &dyn Storage {
        self.inner.storage()
    }

    /// A conversation document's current incarnation and value (see
    /// [`Session::conversation_document_on_line`]).
    pub async fn conversation_document(
        &self,
        token: &DocToken,
        conversation_id: ConversationId,
        context: &Context,
    ) -> Result<Option<LineDocument>> {
        let definition = &token.definition;
        let resolved = resolve_address(definition, DocOwner::Conversation(conversation_id), None)?;
        let Some(loaded) = self
            .inner
            .load_document(definition, &resolved.id, &resolved.address, context)
            .await?
        else {
            return Ok(None);
        };
        check_stored_record_scope(definition, &loaded.record)?;
        check_record_version(
            definition,
            loaded.record.id,
            &loaded.record.kind,
            loaded.stored_version(),
        )?;
        Ok(Some(LineDocument {
            record: loaded.record.clone(),
            version: loaded.value_version,
            value: loaded.tracker.value(),
        }))
    }
}

/// A document's current incarnation and value read on the line.
#[derive(Clone, Debug)]
pub struct LineDocument {
    /// The incarnation.
    pub record: DocumentRecord,
    /// Definition version of `value`.
    pub version: u32,
    /// The immutable value (a JSON object).
    pub value: Arc<Value>,
}

impl Session {
    /// Open a Session kernel over one storage backend.
    pub fn new(storage: Arc<dyn Storage>, options: SessionOptions) -> Session {
        let clock = options.now.unwrap_or_else(|| Arc::new(system_now));
        let retention_ms = document_retention(options.document_retention_ms);
        let hooks = options.hooks.unwrap_or_else(|| Arc::new(NoHooks));
        let inner = Arc::new_cyclic(|weak: &Weak<SessionInner>| SessionInner {
            storage: GuardedStorage {
                storage,
                session: weak.clone(),
                underway: AtomicUsize::new(0),
                drained: tokio::sync::Notify::new(),
                closing: AtomicBool::new(false),
            },
            line: Line {
                tail: Mutex::new(None),
            },
            shared: Mutex::new(Shared_ {
                documents: HashMap::new(),
                idle: IdleList::default(),
                attached: HashMap::new(),
                sweep: None,
                sweep_ids: 0,
                sweep_jobs: 0,
                timers_unavailable: false,
                commit_listeners: Vec::new(),
                internal_listeners: Vec::new(),
                close_listeners: Vec::new(),
                next_listener: 1,
                closing: None,
                failure: None,
            }),
            clock,
            retention_ms,
            hooks,
            failed_tx: watch::channel(None).0,
            closed_tx: watch::channel(None).0,
            weak: weak.clone(),
        });
        Session { inner }
    }

    /// The Session's Storage behind its failure guard; every component reads and writes through it.
    pub fn storage(&self) -> &dyn Storage {
        self.inner.storage()
    }

    /// Run one atomic transaction on the Session mutation line. The position on the line is taken when this
    /// function is called, not when the returned future is first polled. Inside the callback read only through
    /// `tx`: `snapshot()`, `document_state()`, `watch_doc()` and the other Session reads may queue on the line
    /// the callback holds, and then never resolve.
    pub fn commit<T, F, Fut>(
        &self,
        change: F,
        context: &Context,
    ) -> impl Future<Output = Result<T>> + Send + 'static
    where
        T: Send + 'static,
        F: FnOnce(Tx) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        self.commit_with(change, context, None)
    }

    /// Internal commit with a [`TransactionScope`]: it sets the default `tx.create_task()` conversation and the
    /// task attributed to appended entries.
    pub fn commit_with<T, F, Fut>(
        &self,
        change: F,
        context: &Context,
        scope: Option<TransactionScope>,
    ) -> BoxFuture<'static, Result<T>>
    where
        T: Send + 'static,
        F: FnOnce(Tx) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        if let Err(error) = self.inner.assert_usable() {
            return futures::future::ready(Err(error)).boxed();
        }
        let context = context.clone();
        self.inner
            .enqueue(move |inner| inner.run_commit(change, context, scope).boxed())
            .boxed()
    }

    /// Internal: run a read-only job on the mutation line so multi-read derivations observe one committed state.
    pub fn read_on_line<T, F>(&self, job: F) -> BoxFuture<'static, Result<T>>
    where
        T: Send + 'static,
        F: FnOnce(LineAccess) -> BoxFuture<'static, Result<T>> + Send + 'static,
    {
        if let Err(error) = self.inner.assert_usable() {
            return futures::future::ready(Err(error)).boxed();
        }
        self.inner
            .enqueue(move |inner| {
                async move {
                    inner.assert_healthy()?;
                    job(LineAccess { inner }).await
                }
                .boxed()
            })
            .boxed()
    }

    /// Internal: a conversation document's current incarnation and value, for a job already running on the line
    /// (see [`read_on_line`](Self::read_on_line)). Absent documents are `None`.
    pub async fn conversation_document_on_line(
        &self,
        token: &DocToken,
        conversation_id: ConversationId,
        context: &Context,
    ) -> Result<Option<LineDocument>> {
        LineAccess {
            inner: self.inner.clone(),
        }
        .conversation_document(token, conversation_id, context)
        .await
    }

    /// Internal: the error that failed the Session, if one did.
    pub fn failure(&self) -> Option<Error> {
        self.inner.failure()
    }

    /// Internal: resolves with `SessionFailed` the moment the Session fails, before work underway has ended;
    /// never resolves otherwise.
    pub async fn failed(&self) -> Error {
        let mut receiver = self.inner.failed_tx.subscribe();
        loop {
            if let Some(error) = receiver.borrow_and_update().clone() {
                return error;
            }
            if receiver.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    /// Internal: fail the Session with `error`, the first wins, and report it once. The Storage guard calls this;
    /// the Harness also calls it for a failure in its scheduler's own commits.
    pub fn fail(&self, error: Error) {
        self.inner.fail(error);
    }

    /// Internal: forward a non-fatal failure to the hooks' `report`.
    pub fn report(&self, error: &Error) {
        self.inner.report(error);
    }

    /// Internal: throw `SessionFailed` when failed, else an error when closing.
    pub fn assert_usable(&self) -> Result<()> {
        self.inner.assert_usable()
    }

    /// Wall clock of the Session.
    pub fn now(&self) -> u64 {
        self.inner.now()
    }

    // ─── document reads ───────────────────────────────────────────────────────────────────────

    fn resolve(
        &self,
        token: &DocToken,
        owner: DocOwner,
        key: Option<&str>,
    ) -> Result<(Arc<DocDefinition>, crate::documents::ResolvedAddress)> {
        let definition = token.definition.clone();
        let resolved = resolve_address(&definition, owner, key)?;
        Ok((definition, resolved))
    }

    /// The committed value of a singleton document, shared by reference with the cache: the same `Arc` as the
    /// published value of the commit that wrote it. `None` when the document is absent.
    pub async fn snapshot(
        &self,
        token: &DocToken,
        owner: impl Into<DocOwner>,
        context: &Context,
    ) -> Result<Option<Arc<Value>>> {
        self.snapshot_inner(token, owner.into(), None, context)
            .await
    }

    /// [`snapshot`](Self::snapshot) of one family member.
    pub async fn snapshot_family(
        &self,
        token: &DocToken,
        owner: impl Into<DocOwner>,
        key: &str,
        context: &Context,
    ) -> Result<Option<Arc<Value>>> {
        self.snapshot_inner(token, owner.into(), Some(key), context)
            .await
    }

    /// [`snapshot`](Self::snapshot) deserialized into `T`.
    pub async fn snapshot_as<T: DeserializeOwned>(
        &self,
        token: &DocToken,
        owner: impl Into<DocOwner>,
        context: &Context,
    ) -> Result<Option<T>> {
        match self.snapshot(token, owner, context).await? {
            Some(value) => Ok(Some(serde_json::from_value((*value).clone())?)),
            None => Ok(None),
        }
    }

    async fn snapshot_inner(
        &self,
        token: &DocToken,
        owner: DocOwner,
        key: Option<&str>,
        context: &Context,
    ) -> Result<Option<Arc<Value>>> {
        self.inner.assert_usable()?;
        let (definition, resolved) = self.resolve(token, owner, key)?;
        let cached = self
            .inner
            .shared
            .lock()
            .documents
            .get(&resolved.id)
            .cloned();
        let loaded = match cached {
            Some(cached) if cached.value_version == definition.version => {
                self.inner.touch_document(&resolved.id);
                Some(cached)
            }
            _ => {
                let context = context.clone();
                let definition = definition.clone();
                let resolved = resolved.clone();
                self.inner
                    .enqueue(move |inner| {
                        async move {
                            inner.assert_healthy()?;
                            inner
                                .load_document(
                                    &definition,
                                    &resolved.id,
                                    &resolved.address,
                                    &context,
                                )
                                .await
                        }
                        .boxed()
                    })
                    .await?
            }
        };
        let Some(loaded) = loaded else {
            return Ok(None);
        };
        check_stored_record_scope(&definition, &loaded.record)?;
        check_record_version(
            &definition,
            loaded.record.id,
            &loaded.record.kind,
            loaded.stored_version(),
        )?;
        Ok(Some(loaded.tracker.value()))
    }

    /// The value of a rewindable conversation document as of the visible entry `at`.
    pub async fn snapshot_as_of(
        &self,
        token: &DocToken,
        conversation_id: ConversationId,
        at: EntryId,
        context: &Context,
    ) -> Result<Option<Value>> {
        self.snapshot_as_of_inner(token, conversation_id, None, at, context)
            .await
    }

    /// [`snapshot_as_of`](Self::snapshot_as_of) of one family member.
    pub async fn snapshot_as_of_family(
        &self,
        token: &DocToken,
        conversation_id: ConversationId,
        key: &str,
        at: EntryId,
        context: &Context,
    ) -> Result<Option<Value>> {
        self.snapshot_as_of_inner(token, conversation_id, Some(key), at, context)
            .await
    }

    async fn snapshot_as_of_inner(
        &self,
        token: &DocToken,
        conversation_id: ConversationId,
        key: Option<&str>,
        at: EntryId,
        context: &Context,
    ) -> Result<Option<Value>> {
        self.inner.assert_usable()?;
        let (definition, resolved) =
            self.resolve(token, DocOwner::Conversation(conversation_id), key)?;
        if !matches!(resolved.address.scope, DocumentScope::Conversation { .. }) {
            return Err(Error::type_error(
                "Session.snapshotAsOf() requires a conversation document",
            ));
        }
        let context = context.clone();
        self.inner
            .enqueue(move |inner| {
                async move {
                    inner.assert_healthy()?;
                    let stored_entry = inner
                        .storage
                        .visible_entry(conversation_id, at, &context)
                        .await?
                        .ok_or_else(|| {
                            Error::msg(format!(
                                "Entry {at} is not visible from conversation {conversation_id}"
                            ))
                        })?;
                    let mut address = resolved.address.clone();
                    address.scope = DocumentScope::Conversation {
                        conversation_id: stored_entry.entry.conversation_id,
                    };
                    let point = DocumentPoint::At(stored_entry.commit_seq);
                    let Some(record) = inner
                        .storage
                        .find_document(&address, point, &context)
                        .await?
                    else {
                        return Ok(None);
                    };
                    let stored = inner
                        .storage
                        .document(record.id, point, &context)
                        .await?
                        .ok_or_else(|| {
                            Error::msg(format!(
                                "Historical document {} ({}) cannot be read",
                                record.id, record.kind
                            ))
                        })?;
                    Ok(Some(Value::Object(materialize_document(
                        &definition,
                        &stored,
                    )?)))
                }
                .boxed()
            })
            .await
    }

    // ─── observation ──────────────────────────────────────────────────────────────────────────

    /// A disposable, read-only state bound to the committed incarnation of a singleton document. Never creates
    /// an absent document (`None`), and never follows a replacement incarnation: after retirement the state's
    /// value is `None`.
    pub async fn document_state(
        &self,
        token: &DocToken,
        owner: impl Into<DocOwner>,
        context: &Context,
    ) -> Result<Option<DocumentState>> {
        self.document_state_inner(token, owner.into(), None, context)
            .await
    }

    /// [`document_state`](Self::document_state) of one family member.
    pub async fn document_state_family(
        &self,
        token: &DocToken,
        owner: impl Into<DocOwner>,
        key: &str,
        context: &Context,
    ) -> Result<Option<DocumentState>> {
        self.document_state_inner(token, owner.into(), Some(key), context)
            .await
    }

    async fn document_state_inner(
        &self,
        token: &DocToken,
        owner: DocOwner,
        key: Option<&str>,
        context: &Context,
    ) -> Result<Option<DocumentState>> {
        self.inner.assert_usable()?;
        let (definition, resolved) = self.resolve(token, owner, key)?;
        let context = context.clone();
        self.inner
            .enqueue(move |inner| {
                async move {
                    inner.assert_healthy()?;
                    let Some(loaded) = inner
                        .load_document(&definition, &resolved.id, &resolved.address, &context)
                        .await?
                    else {
                        return Ok(None);
                    };
                    check_stored_record_scope(&definition, &loaded.record)?;
                    check_record_version(
                        &definition,
                        loaded.record.id,
                        &loaded.record.kind,
                        loaded.stored_version(),
                    )?;
                    let parts = DetachParts::new();
                    let core = StateCore::new(loaded.tracker.value(), parts.release());
                    let advance_core = core.clone();
                    let close_core = core.clone();
                    attach_observer(
                        &inner,
                        &loaded,
                        &parts,
                        true,
                        Box::new(move |value, _ops, frame_context| {
                            advance_core.advance(value, frame_context)
                        }),
                        Box::new(move |_failure| close_core.close_session()),
                    )?;
                    Ok(Some(DocumentState::new(core)))
                }
                .boxed()
            })
            .await
    }

    /// A serialized exact-frame watch bound to the committed incarnation of a singleton document. Never creates
    /// an absent document (`None`). The watch ends when `context` is cancelled.
    pub async fn watch_doc(
        &self,
        token: &DocToken,
        owner: impl Into<DocOwner>,
        context: &Context,
    ) -> Result<Option<CommittedWatch>> {
        self.watch_doc_inner(token, owner.into(), None, context)
            .await
    }

    /// [`watch_doc`](Self::watch_doc) of one family member.
    pub async fn watch_doc_family(
        &self,
        token: &DocToken,
        owner: impl Into<DocOwner>,
        key: &str,
        context: &Context,
    ) -> Result<Option<CommittedWatch>> {
        self.watch_doc_inner(token, owner.into(), Some(key), context)
            .await
    }

    async fn watch_doc_inner(
        &self,
        token: &DocToken,
        owner: DocOwner,
        key: Option<&str>,
        context: &Context,
    ) -> Result<Option<CommittedWatch>> {
        self.inner.assert_usable()?;
        let (definition, resolved) = self.resolve(token, owner, key)?;
        let signal = context.abort_signal().cloned();
        let cancelled = move || signal.as_ref().and_then(|signal| signal.reason());
        let job_cancelled = cancelled.clone();
        let job_context = context.clone();
        let watch = self
            .inner
            .enqueue(move |inner| {
                async move {
                    inner.assert_healthy()?;
                    if let Some(reason) = job_cancelled() {
                        return Err(Error::Aborted(AbortError::new(reason)));
                    }
                    let loaded = inner
                        .load_document(&definition, &resolved.id, &resolved.address, &job_context)
                        .await?;
                    if let Some(reason) = job_cancelled() {
                        return Err(Error::Aborted(AbortError::new(reason)));
                    }
                    let Some(loaded) = loaded else {
                        return Ok(None);
                    };
                    check_stored_record_scope(&definition, &loaded.record)?;
                    check_record_version(
                        &definition,
                        loaded.record.id,
                        &loaded.record.kind,
                        loaded.stored_version(),
                    )?;
                    let parts = DetachParts::new();
                    let report_inner = inner.clone();
                    let core = WatchCore::new(
                        loaded.tracker.value(),
                        parts.release(),
                        Arc::new(move |error| report_inner.report(error)),
                        None,
                    );
                    let advance_core = core.clone();
                    let close_core = core.clone();
                    attach_observer(
                        &inner,
                        &loaded,
                        &parts,
                        false,
                        Box::new(move |value, ops, frame_context| {
                            advance_core.advance(value, ops, frame_context)
                        }),
                        Box::new(move |failure| close_core.close_session(failure)),
                    )?;
                    Ok(Some(CommittedWatch::new(core)))
                }
                .boxed()
            })
            .await?;
        let Some(watch) = watch else {
            return Ok(None);
        };
        if let Some(reason) = cancelled() {
            watch.cancel();
            return Err(Error::Aborted(AbortError::new(reason)));
        }
        if let Some(signal) = context.abort_signal() {
            watch.observe_cancellation(signal.clone())?;
        }
        Ok(Some(watch))
    }

    // ─── lifecycle ────────────────────────────────────────────────────────────────────────────

    /// Seal admission, settle admitted commits, then close storage. Idempotent; every call awaits the same
    /// shutdown.
    ///
    /// Eager: admission is sealed when `close` is called, not when the returned future is first polled.
    pub fn close(&self, context: &Context) -> BoxFuture<'static, Result<()>> {
        let closing = self.inner.clone().close_future(context.clone());
        let context = context.clone();
        async move {
            match await_with_context(closing, &context).await {
                Ok(result) => result,
                Err(error) => Err(Error::Aborted(error)),
            }
        }
        .boxed()
    }

    /// Settles once the Session has closed, Storage included: after `close()`, or after the first failed Storage
    /// call, which closes the Session itself. A failed Session is reopened from Storage; nothing else is left to
    /// clean up.
    pub async fn closed(&self) -> SessionEnd {
        let mut receiver = self.inner.closed_tx.subscribe();
        loop {
            if let Some(end) = receiver.borrow_and_update().clone() {
                return end;
            }
            if receiver.changed().await.is_err() {
                return SessionEnd::Closed;
            }
        }
    }

    /// Observe complete commits synchronously after adoption. The listener must not block or call Session
    /// APIs; a panic is reported. Returns a function that unsubscribes.
    pub fn subscribe_commits(
        &self,
        listener: impl Fn(&CommitPublication, &Context) + Send + Sync + 'static,
    ) -> Result<Box<dyn FnOnce() + Send + Sync>> {
        self.inner.assert_usable()?;
        let id = {
            let mut shared = self.inner.shared.lock();
            let id = shared.next_listener;
            shared.next_listener += 1;
            shared.commit_listeners.push((id, Arc::new(listener)));
            id
        };
        let inner = self.inner.clone();
        Ok(Box::new(move || {
            inner
                .shared
                .lock()
                .commit_listeners
                .retain(|(candidate, _)| *candidate != id);
        }))
    }

    /// Internal: `subscribe_commits` for the Session's own components, whose state follows each commit. A panic
    /// leaves that state behind storage, so it fails the Session instead of being reported. They run before
    /// host listeners.
    pub fn observe_commits(
        &self,
        listener: impl Fn(&CommitPublication, &Context) + Send + Sync + 'static,
    ) -> Result<Box<dyn FnOnce() + Send + Sync>> {
        self.inner.assert_usable()?;
        Ok(observe_commits(&self.inner, Arc::new(listener)))
    }

    /// Observe close synchronously when it begins, also when a failed Storage call closes the Session. The
    /// listener must not block or call Session APIs. Returns a function that unsubscribes.
    pub fn subscribe_close(
        &self,
        listener: impl Fn() + Send + Sync + 'static,
    ) -> Result<Box<dyn FnOnce() + Send + Sync>> {
        self.inner.assert_usable()?;
        Ok(subscribe_close(&self.inner, Arc::new(listener)))
    }

    /// Drop every loaded tracker on the mutation line; later access cold-loads from Storage.
    pub async fn unload_documents(&self) -> Result<()> {
        self.inner
            .enqueue(|inner| {
                async move {
                    let mut shared = inner.shared.lock();
                    shared.documents.clear();
                    shared.idle.clear();
                    Ok(())
                }
                .boxed()
            })
            .await
    }

    /// Internal, for tests: how many documents the cache holds, how many are idle, how many incarnations are
    /// pinned, and how many sweep jobs were queued on the line so far.
    pub fn document_cache_sizes(&self) -> DocumentCacheSizes {
        let shared = self.inner.shared.lock();
        DocumentCacheSizes {
            cached: shared.documents.len(),
            idle: shared.idle.by_address.len(),
            attached: shared.attached.len(),
            sweeps: shared.sweep_jobs,
        }
    }
}

fn observe_commits(
    inner: &Arc<SessionInner>,
    listener: CommitListener,
) -> Box<dyn FnOnce() + Send + Sync> {
    let id = {
        let mut shared = inner.shared.lock();
        let id = shared.next_listener;
        shared.next_listener += 1;
        shared.internal_listeners.push((id, listener));
        id
    };
    let inner = inner.clone();
    Box::new(move || {
        inner
            .shared
            .lock()
            .internal_listeners
            .retain(|(candidate, _)| *candidate != id);
    })
}

fn subscribe_close(
    inner: &Arc<SessionInner>,
    listener: Arc<dyn Fn() + Send + Sync>,
) -> Box<dyn FnOnce() + Send + Sync> {
    let id = {
        let mut shared = inner.shared.lock();
        let id = shared.next_listener;
        shared.next_listener += 1;
        shared.close_listeners.push((id, listener));
        id
    };
    let inner = inner.clone();
    Box::new(move || {
        inner
            .shared
            .lock()
            .close_listeners
            .retain(|(candidate, _)| *candidate != id);
    })
}

/// The subscriptions and pin of one attached observer, released together exactly once.
#[derive(Clone)]
struct DetachParts {
    parts: Arc<Mutex<Vec<Box<dyn FnOnce() + Send>>>>,
    released: Arc<AtomicBool>,
}

impl DetachParts {
    fn new() -> Self {
        DetachParts {
            parts: Arc::new(Mutex::new(Vec::new())),
            released: Arc::new(AtomicBool::new(false)),
        }
    }

    fn push(&self, part: Box<dyn FnOnce() + Send>) {
        self.parts.lock().push(part);
    }

    /// The observer's `release`: runs every part once.
    fn release(&self) -> Box<dyn FnOnce() + Send> {
        let this = self.clone();
        Box::new(move || {
            if this.released.swap(true, Ordering::AcqRel) {
                return;
            }
            let parts = std::mem::take(&mut *this.parts.lock());
            for part in parts {
                part();
            }
        })
    }
}

/// Operations an observer applies for one committed change. An observer hydrated under another definition
/// version holds a differently shaped value, so it receives the new value as a root replacement instead of
/// operations for that shape.
fn observed_operations(observed_version: &mut u32, change: &DocumentCommitChange) -> Vec<Op> {
    let DocumentCommitChange::Document {
        value,
        version,
        ops,
        ..
    } = change
    else {
        return Vec::new();
    };
    let Some(value) = value else {
        return retirement_operations();
    };
    if *version == Some(*observed_version) {
        return ops.clone();
    }
    if let Some(version) = version {
        *observed_version = *version;
    }
    vec![Op::Replace((**value).clone())]
}

type Advance = Box<dyn Fn(ObservedValue, Vec<Op>, &Context) + Send + Sync>;
type CloseObserver = Box<dyn Fn(Option<Error>) + Send + Sync>;

/// Attach an observer to one committed incarnation: pin it, forward this incarnation's committed changes and
/// the Session's close. `parts` releases the pin and both subscriptions.
fn attach_observer(
    inner: &Arc<SessionInner>,
    loaded: &Arc<LoadedDocument>,
    parts: &DetachParts,
    state_frames: bool,
    advance: Advance,
    on_close: CloseObserver,
) -> Result<()> {
    // A Session that began closing during the load refuses the observer, as `observeCommits` does in TypeScript;
    // it would never hear the close it missed.
    inner.assert_usable()?;
    // Attached, the incarnation stays cached; once its last observer detaches, or it retires, it is idle again.
    let unpin = Arc::new(Mutex::new(Some(
        inner.pin_document(&loaded.address_id, loaded.record.id),
    )));
    let unpin_for_parts = unpin.clone();
    parts.push(Box::new(move || {
        if let Some(unpin) = unpin_for_parts.lock().take() {
            unpin();
        }
    }));
    let observed = Mutex::new(loaded.value_version);
    let record_id = loaded.record.id;
    let frame_unpin = unpin.clone();
    let unsubscribe_commit = observe_commits(
        inner,
        Arc::new(move |publication, context| {
            for change in &publication.changes {
                let CommitChange::Document(change) = change else {
                    continue;
                };
                let DocumentCommitChange::Document { record, value, .. } = change else {
                    continue;
                };
                if record.id != record_id {
                    continue;
                }
                // A document state's frames carry no caller cancellation; a watch observes its own cancellation.
                let frame_context = if state_frames {
                    without_abort_signal(context)
                } else {
                    context.clone()
                };
                let ops = observed_operations(&mut observed.lock(), change);
                // A migration-only base changes nothing for an observer of the new version.
                if ops.is_empty() {
                    continue;
                }
                // A retired incarnation never changes again: its observers keep their last value but pin nothing.
                if value.is_none() {
                    if let Some(unpin) = frame_unpin.lock().take() {
                        unpin();
                    }
                }
                advance(value.clone(), ops, &frame_context);
            }
        }),
    );
    parts.push(Box::new(move || unsubscribe_commit()));
    let close_inner = inner.clone();
    let unsubscribe_close =
        subscribe_close(inner, Arc::new(move || on_close(close_inner.failure())));
    parts.push(Box::new(move || unsubscribe_close()));
    Ok(())
}

#[allow(dead_code)]
fn _assert_send_sync() {
    fn check<T: Send + Sync>() {}
    check::<Session>();
    let _: Option<Pin<Box<dyn Future<Output = ()> + Send>>> = None;
    let _ = JsonValue::Null;
}
