//! Durable task scheduler of one Harness. Port of `harness/scheduler.ts`.
//!
//! `state.live` mirrors every committed non-terminal task record: pending, running, waiting, and completing. The
//! synchronous commit listener updates it on the Session line, so code running on the line reads exactly the
//! committed state from it.
//!
//! Tasks and conversations form one ownership tree: a task's parent is its owner task, or its conversation; a
//! conversation's parent is its owner task, if any. Walks up that tree decide what reaches one task.
//!
//! Deviation from the TypeScript scheduler: its bounded-memory downward index (`#below`, `#dropQueue`, the sweep,
//! `#roots`) is not ported. Questions about what lies below a node are answered by walking up from each live task
//! (`below_live`), which is linear in live work per question instead of in the size of the subtree, and the owner
//! edges and ended-task nodes the walks pass through are kept for the life of the Harness. Chains are loaded from
//! Storage on demand by `load_chains`, as in TypeScript.
//!
//! Invariant: every task transition is decided and written by one callback serialized on the Session line. That covers
//! reservation, marks, runtime commits, finalization, and the synchronous step before each phase, which applies the
//! precedence rules and writes a fault or handover. Handlers and joins run off the line.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::FutureExt;
use parking_lot::Mutex;
use pi_chord::context::{
    await_with_context, with_abort_signal, AbortController, AbortSignal, Context,
};
use tokio::sync::watch;

use super::context::ContextRange;
use super::harness::ConversationHandle;
use super::inbox::withdraw_queued_inputs;
use super::live::settle_scheduler_outcome;
use super::models::Models;
use super::registry::{Registry, RegistrySnapshot};
use super::runtime::{Phase, TaskRuntime};
use super::task::{NextTaskState, Task};
use super::types::{
    Agent, BlockedReason, ExecutionEnv, Scheduling, Settings, TaskInspection, TaskInspectionState,
};
use super::util::{closed_error, scan_all, Waiters};
use crate::error::{Error, Result};
use crate::ids::{ConversationId, TaskId};
use crate::session::{Session, Tx};
use crate::types::{
    CommitChange, CommitPublication, JoinPolicy, SubmissionQuery, SubmissionStatus,
    TaskAbortReason, TaskOutcome, TaskOutcomeError, TaskQuery, TaskRecord, TaskState, TaskStatus,
};

const SCAN_PAGE_SIZE: usize = 256;
const LIVE_STATUSES: [TaskStatus; 4] = [
    TaskStatus::Pending,
    TaskStatus::Running,
    TaskStatus::Waiting,
    TaskStatus::Completing,
];

/// Terminal outcomes the scheduler writes without running task code: `faulted` and `orphaned`.
pub type SchedulerOutcome = TaskOutcome;

/// An invocation a conversation handle is bound to: its signal, and a check that fails once it ended.
#[derive(Clone)]
pub struct InvocationBinding {
    /// Cancelled when the invocation ends.
    pub signal: AbortSignal,
    /// Fails once the invocation ended.
    pub check: Arc<dyn Fn() -> Result<()> + Send + Sync>,
}

/// Options of [`TaskScheduler::new`].
pub struct SchedulerOptions {
    /// The Session.
    pub session: Session,
    /// The registry.
    pub registry: Registry,
    /// Model access.
    pub models: Models,
    /// Resolve a conversation's agent against a snapshot; the runtime calls it at most once per phase.
    pub agent: Arc<
        dyn Fn(ConversationId, RegistrySnapshot, Context) -> BoxFuture<'static, Result<Agent>>
            + Send
            + Sync,
    >,
    /// Resolve the settings; read at each access.
    pub settings: Arc<dyn Fn() -> Settings + Send + Sync>,
    /// Build a conversation's environment.
    pub env: Arc<
        dyn Fn(ConversationId, Context) -> BoxFuture<'static, Result<Option<Arc<dyn ExecutionEnv>>>>
            + Send
            + Sync,
    >,
    /// The clock.
    pub now: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// Non-fatal error sink.
    pub report: Arc<dyn Fn(Error) + Send + Sync>,
    /// Invocation-bound handle of an existing conversation.
    pub conversation: Arc<
        dyn Fn(
                ConversationId,
                InvocationBinding,
                Context,
            ) -> BoxFuture<'static, Result<Option<ConversationHandle>>>
            + Send
            + Sync,
    >,
    /// Context for scheduler commits and invocations; carries no caller cancellation.
    pub context: Context,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Run,
    Abort,
}

/// One in-memory execution of a task in run or abort mode.
pub(crate) struct Invocation {
    pub(crate) task_id: TaskId,
    pub(crate) conversation_id: ConversationId,
    pub(crate) mode: Mode,
    pub(crate) controller: AbortController,
    /// Context passed to handlers; cancelled by `controller`.
    pub(crate) context: Context,
    pub(crate) ended: AtomicBool,
    done: watch::Sender<bool>,
}

impl Invocation {
    pub(crate) fn ended_error(&self) -> Error {
        Error::msg(format!("Task {} invocation has ended", self.task_id))
    }

    pub(crate) fn is_ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    pub(crate) fn check(&self) -> Result<()> {
        if self.is_ended() {
            Err(self.ended_error())
        } else {
            Ok(())
        }
    }

    async fn done(&self) {
        let mut receiver = self.done.subscribe();
        let _ = receiver.wait_for(|done| *done).await;
    }

    fn finish(&self) {
        self.done.send_replace(true);
    }
}

/// The immutable ownership fields of a task.
#[derive(Clone, Debug)]
struct TaskNode {
    conversation_id: ConversationId,
    owner: Option<TaskId>,
    background: bool,
}

impl TaskNode {
    fn of(record: &TaskRecord) -> Self {
        TaskNode {
            conversation_id: record.conversation_id,
            owner: record.owner,
            background: record.background,
        }
    }

    fn parent(&self) -> Up {
        match self.owner {
            Some(task) => Up::Task(task),
            None => Up::Conversation(self.conversation_id),
        }
    }
}

/// Where a walk up the ownership tree continues: an owner task, or a conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Up {
    Task(TaskId),
    Conversation(ConversationId),
}

/// One step of a walk up.
enum Step {
    Task(TaskNode),
    Conversation(ConversationId),
    Unknown,
}

/// Where ordinary ownership traversal starts.
#[derive(Clone, Copy)]
enum Scope {
    Conversation(ConversationId),
    Roots,
}

/// Candidate records a commit staged; they override committed records in ownership walks.
#[derive(Default)]
struct Overlay {
    tasks: HashMap<TaskId, TaskRecord>,
    edges: HashMap<ConversationId, Option<TaskId>>,
}

impl Overlay {
    fn of(tx: &Tx) -> Overlay {
        Overlay {
            tasks: tx
                .staged_tasks()
                .into_iter()
                .map(|record| (record.id, record))
                .collect(),
            edges: tx
                .staged_conversations()
                .into_iter()
                .map(|record| (record.id, record.owner.map(|owner| owner.task_id)))
                .collect(),
        }
    }
}

enum Fit {
    Fits {
        task: Task,
        migrates: bool,
    },
    Blocked {
        reason: BlockedReason,
        error: Option<String>,
    },
}

enum Resolution {
    Ready { task: Task, record: TaskRecord },
    Blocked { reason: BlockedReason },
}

pub(crate) struct Reservation {
    invocation: Arc<Invocation>,
    task: Task,
    snapshot: RegistrySnapshot,
}

struct KeptContext {
    range: ContextRange,
    idle_since: Option<u64>,
}

#[derive(Default)]
struct State {
    live: HashMap<TaskId, TaskRecord>,
    contexts: HashMap<ConversationId, KeptContext>,
    invocations: HashMap<TaskId, Arc<Invocation>>,
    failed_migrations: HashMap<TaskId, (Task, String)>,
    edges: HashMap<ConversationId, Option<TaskId>>,
    settled: HashMap<TaskId, TaskNode>,
    intent: BTreeSet<TaskId>,
    runnable: BTreeSet<TaskId>,
    finalize_checks: BTreeSet<TaskId>,
    fail_fast_checks: BTreeSet<TaskId>,
    abandoned: BTreeSet<TaskId>,
    unresolved_tasks: BTreeSet<TaskId>,
    unresolved_conversations: BTreeSet<ConversationId>,
    reconcile_scheduled: bool,
    cascade_pending: bool,
    unsubscribe_registry: Option<Box<dyn FnOnce() + Send + Sync>>,
    enabled: bool,
    closing: bool,
    dirty: bool,
    draining: bool,
}

fn failed_outcome(record: &TaskRecord) -> bool {
    match &record.state {
        TaskState::Completing { outcome } | TaskState::Terminal { outcome } => {
            !matches!(outcome, TaskOutcome::Completed { .. })
        }
        _ => false,
    }
}

/// A live owner's durable cancellation intent: its abort mark, or a held outcome other than `completed`.
fn cancellation_intent(record: &TaskRecord) -> bool {
    record.state.status() != TaskStatus::Terminal
        && (record.abort_requested || failed_outcome(record))
}

fn is_terminal(record: &TaskRecord) -> bool {
    record.state.status() == TaskStatus::Terminal
}

/// Replace a live record's state; memos disappear once an outcome is decided.
fn with_state(record: &TaskRecord, state: TaskState) -> TaskRecord {
    let mut next = record.clone();
    if matches!(
        state,
        TaskState::Terminal { .. } | TaskState::Completing { .. }
    ) {
        next.memos = None;
    }
    next.state = state;
    next
}

/// The record with an abort mark: `restart` for an abandonment; without a reason, a request, which replaces `restart`.
fn with_abort_mark(record: &TaskRecord, reason: Option<TaskAbortReason>) -> TaskRecord {
    let mut next = record.clone();
    next.abort_requested = true;
    next.abort_reason = reason;
    next
}

fn checkpoint_value(record: &TaskRecord) -> serde_json::Value {
    super::task::checkpoint_of(record).clone()
}

fn can_reserve(task: &Task, record: &TaskRecord) -> bool {
    let definition = &task.definition;
    definition.version == record.version
        || (definition.version > record.version && definition.migrate.is_some())
}

fn missing_migration(record: &TaskRecord, task: &Task) -> Error {
    Error::msg(format!(
        "Task {} version {} has no migration from {}",
        record.kind, task.definition.version, record.version
    ))
}

impl State {
    fn node(&self, id: TaskId, overlay: Option<&Overlay>) -> Option<TaskNode> {
        if let Some(record) = overlay.and_then(|overlay| overlay.tasks.get(&id)) {
            return Some(TaskNode::of(record));
        }
        self.live
            .get(&id)
            .map(TaskNode::of)
            .or_else(|| self.settled.get(&id).cloned())
    }

    fn edge(&self, id: ConversationId, overlay: Option<&Overlay>) -> Option<Option<TaskId>> {
        if let Some(edge) = overlay.and_then(|overlay| overlay.edges.get(&id)) {
            return Some(*edge);
        }
        self.edges.get(&id).copied()
    }

    fn live_record<'a>(
        &'a self,
        id: TaskId,
        overlay: Option<&'a Overlay>,
    ) -> Option<&'a TaskRecord> {
        overlay
            .and_then(|overlay| overlay.tasks.get(&id))
            .or_else(|| self.live.get(&id))
    }

    /// Walk up from `start`: owner tasks and conversations, ending at an ownerless root or an edge not loaded yet.
    fn above(&self, start: Up, overlay: Option<&Overlay>) -> Vec<Step> {
        let mut steps = Vec::new();
        let mut at = Some(start);
        while let Some(current) = at {
            match current {
                Up::Task(id) => {
                    let Some(node) = self.node(id, overlay) else {
                        steps.push(Step::Unknown);
                        return steps;
                    };
                    at = Some(node.parent());
                    steps.push(Step::Task(node));
                }
                Up::Conversation(id) => {
                    steps.push(Step::Conversation(id));
                    match self.edge(id, overlay) {
                        None => {
                            steps.push(Step::Unknown);
                            return steps;
                        }
                        Some(None) => at = None,
                        Some(Some(owner)) => at = Some(Up::Task(owner)),
                    }
                }
            }
        }
        steps
    }

    /// Every live task, with overlay candidates in place of committed records.
    fn live_records(&self, overlay: Option<&Overlay>) -> Vec<TaskRecord> {
        let mut records: HashMap<TaskId, &TaskRecord> =
            self.live.iter().map(|(id, record)| (*id, record)).collect();
        if let Some(overlay) = overlay {
            for (id, record) in &overlay.tasks {
                records.insert(*id, record);
            }
        }
        let mut live: Vec<TaskRecord> = records
            .into_values()
            .filter(|record| !is_terminal(record))
            .cloned()
            .collect();
        live.sort_by_key(|record| record.id);
        live
    }

    /// The live tasks below `start` that a walk down reaches: background tasks are reached but not entered unless
    /// `cross_background`, and neither are the tasks `enter` rejects.
    fn below_live(
        &self,
        start: Up,
        cross_background: bool,
        enter: &dyn Fn(TaskId) -> bool,
        overlay: Option<&Overlay>,
    ) -> Vec<TaskRecord> {
        let mut found = Vec::new();
        'candidates: for record in self.live_records(overlay) {
            if matches!(start, Up::Task(id) if id == record.id) {
                continue;
            }
            let mut at = Some(TaskNode::of(&record).parent());
            while let Some(current) = at {
                if current == start {
                    found.push(record);
                    continue 'candidates;
                }
                match current {
                    Up::Task(id) => {
                        let Some(node) = self.node(id, overlay) else {
                            continue 'candidates;
                        };
                        if (node.background && !cross_background) || !enter(id) {
                            continue 'candidates;
                        }
                        at = Some(node.parent());
                    }
                    Up::Conversation(id) => match self.edge(id, overlay) {
                        Some(Some(owner)) => at = Some(Up::Task(owner)),
                        _ => continue 'candidates,
                    },
                }
            }
        }
        found
    }

    /// The live ordinary owned work of `owner`: the live non-background tasks below it that a walk down reaches
    /// without entering a background task.
    fn owned_live(
        &self,
        owner: TaskId,
        overlay: Option<&Overlay>,
        done: &HashSet<TaskId>,
    ) -> Vec<TaskId> {
        self.below_live(Up::Task(owner), false, &|id| !done.contains(&id), overlay)
            .into_iter()
            .filter(|record| !record.background)
            .map(|record| record.id)
            .collect()
    }

    fn has_owned_live(
        &self,
        owner: TaskId,
        overlay: Option<&Overlay>,
        done: &HashSet<TaskId>,
    ) -> bool {
        !self.owned_live(owner, overlay, done).is_empty()
    }

    /// Whether ordinary traversal from `scope` reaches `start`. `None` while an edge is not loaded.
    fn in_scope(&self, start: Up, scope: Scope, cross_background: bool) -> Option<bool> {
        for step in self.above(start, None) {
            match step {
                Step::Unknown => return None,
                Step::Conversation(id) => {
                    if matches!(scope, Scope::Conversation(target) if target == id) {
                        return Some(true);
                    }
                }
                Step::Task(node) => {
                    if node.background && !cross_background {
                        return Some(false);
                    }
                }
            }
        }
        Some(matches!(scope, Scope::Roots))
    }

    /// The nearest live owner above `start` whose cancellation intent reaches it, if any.
    fn cancelling_owner(&self, start: Up) -> Option<TaskRecord> {
        if self.intent.is_empty() {
            return None;
        }
        let mut at = Some(start);
        while let Some(current) = at {
            match current {
                Up::Task(id) => {
                    let node = self.node(id, None)?;
                    if let Some(live) = self.live.get(&id) {
                        if cancellation_intent(live) {
                            return Some(live.clone());
                        }
                    }
                    if node.background {
                        return None;
                    }
                    at = Some(node.parent());
                }
                Up::Conversation(id) => match self.edges.get(&id) {
                    Some(Some(owner)) => at = Some(Up::Task(*owner)),
                    _ => return None,
                },
            }
        }
        None
    }

    fn below_cancelled(&self, start: Up) -> bool {
        self.cancelling_owner(start).is_some()
    }

    /// The nearest live task above ended ordinary work `node`: the one that work held, if any. Work at or below a
    /// background task holds nothing above it.
    fn nearest_live_above(&self, node: &TaskNode, overlay: Option<&Overlay>) -> Option<TaskRecord> {
        let mut current = node.clone();
        while !current.background {
            let owner = match current.owner {
                Some(owner) => owner,
                None => match self.edge(current.conversation_id, overlay) {
                    Some(Some(owner)) => owner,
                    _ => return None,
                },
            };
            if let Some(record) = self.live_record(owner, overlay) {
                if !is_terminal(record) {
                    return Some(record.clone());
                }
            }
            current = self.node(owner, overlay)?;
        }
        None
    }

    fn note_unresolved(&mut self, node: &TaskNode) {
        match node.parent() {
            Up::Task(id) => {
                if !self.live.contains_key(&id) && !self.settled.contains_key(&id) {
                    self.unresolved_tasks.insert(id);
                }
            }
            Up::Conversation(id) => {
                if !self.edges.contains_key(&id) {
                    self.unresolved_conversations.insert(id);
                }
            }
        }
    }

    /// Bring the scheduler's sets in line with a task's committed record.
    fn track(&mut self, previous: Option<&TaskRecord>, record: &TaskRecord) {
        let id = record.id;
        if is_terminal(record) {
            let node = TaskNode::of(record);
            self.live.remove(&id);
            self.intent.remove(&id);
            self.runnable.remove(&id);
            self.finalize_checks.remove(&id);
            self.settled.insert(id, node.clone());
            // The nearest live task above ended ordinary work may be free now.
            if let Some(above) = self.nearest_live_above(&node, None) {
                if above.state.status() == TaskStatus::Completing {
                    self.finalize_checks.insert(above.id);
                } else if above.abort_requested {
                    self.runnable.insert(above.id);
                }
            }
            let waiters: Vec<TaskId> = self
                .live
                .values()
                .filter(|candidate| matches!(&candidate.state, TaskState::Waiting { on, .. } if on.contains(&id)))
                .map(|candidate| candidate.id)
                .collect();
            for waiter in waiters {
                self.runnable.insert(waiter);
            }
            self.note_unresolved(&node);
            return;
        }
        self.live.insert(id, record.clone());
        if previous.is_none() {
            let node = TaskNode::of(record);
            self.note_unresolved(&node);
        }
        if cancellation_intent(record) {
            self.intent.insert(id);
        } else {
            self.intent.remove(&id);
        }
        if record.state.status() == TaskStatus::Completing {
            self.runnable.remove(&id);
            self.finalize_checks.insert(id);
        } else {
            self.runnable.insert(id);
        }
    }

    /// No live non-background task in the scope; a task whose owner edges are not loaded yet counts as inside.
    fn idle(&self, conversation_id: Option<ConversationId>) -> bool {
        let scope = match conversation_id {
            Some(id) => Scope::Conversation(id),
            None => Scope::Roots,
        };
        for record in self.live.values() {
            if record.background {
                continue;
            }
            let node = TaskNode::of(record);
            if self.in_scope(node.parent(), scope, false) != Some(false) {
                return false;
            }
        }
        true
    }
}

pub(crate) struct SchedInner {
    pub(crate) session: Session,
    pub(crate) registry: Registry,
    pub(crate) models: Models,
    pub(crate) agent: Arc<
        dyn Fn(ConversationId, RegistrySnapshot, Context) -> BoxFuture<'static, Result<Agent>>
            + Send
            + Sync,
    >,
    pub(crate) settings: Arc<dyn Fn() -> Settings + Send + Sync>,
    pub(crate) env: Arc<
        dyn Fn(ConversationId, Context) -> BoxFuture<'static, Result<Option<Arc<dyn ExecutionEnv>>>>
            + Send
            + Sync,
    >,
    pub(crate) now: Arc<dyn Fn() -> u64 + Send + Sync>,
    pub(crate) report: Arc<dyn Fn(Error) + Send + Sync>,
    pub(crate) conversation: Arc<
        dyn Fn(
                ConversationId,
                InvocationBinding,
                Context,
            ) -> BoxFuture<'static, Result<Option<ConversationHandle>>>
            + Send
            + Sync,
    >,
    pub(crate) context: Context,
    state: Mutex<State>,
    task_waiters: Waiters<TaskId, TaskRecord>,
    idle_waiters: Waiters<Option<ConversationId>, ()>,
}

/// Durable task scheduler of one Harness. Cheap to clone; clones are the same scheduler.
#[derive(Clone)]
pub struct TaskScheduler {
    pub(crate) inner: Arc<SchedInner>,
}

/// Result of [`TaskScheduler::abort`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbortTaskResult {
    /// The abort mark is committed.
    Marked,
    /// The task was already terminal.
    Terminal,
}

impl TaskScheduler {
    /// A scheduler; call [`TaskScheduler::open`] before use.
    pub fn new(options: SchedulerOptions) -> Self {
        TaskScheduler {
            inner: Arc::new(SchedInner {
                session: options.session,
                registry: options.registry,
                models: options.models,
                agent: options.agent,
                settings: options.settings,
                env: options.env,
                now: options.now,
                report: options.report,
                conversation: options.conversation,
                context: options.context,
                state: Mutex::new(State::default()),
                task_waiters: Waiters::new(),
                idle_waiters: Waiters::new(),
            }),
        }
    }

    /// The Session's storage behind its failure guard.
    fn storage(&self) -> &dyn crate::types::Storage {
        self.inner.session.storage()
    }

    /// Load live tasks and change surviving `running` tasks back to `pending`. Dispatches nothing.
    pub async fn open(&self, context: &Context) -> Result<()> {
        let me = self.clone();
        let _unsub = self
            .inner
            .session
            .observe_commits(move |publication, _| me.observe(publication))?;
        let me = self.clone();
        let _unsub2 = self.inner.session.subscribe_close(move || me.seal())?;
        let me = self.clone();
        let unsubscribe = self.inner.registry.subscribe(move || me.kick());
        self.inner.state.lock().unsubscribe_registry = Some(unsubscribe);
        let me = self.clone();
        self.inner
            .session
            .commit(
                move |tx| async move {
                    // Every table read before the first write.
                    let mut scans = Vec::new();
                    for status in LIVE_STATUSES {
                        let query = TaskQuery {
                            status: Some(status),
                            ..Default::default()
                        };
                        let tx = tx.clone();
                        scans.push(
                            scan_all(|cursor| {
                                let tx = tx.clone();
                                let query = query.clone();
                                async move {
                                    tx.scan_tasks(&query, SCAN_PAGE_SIZE, cursor.as_ref()).await
                                }
                            })
                            .await?,
                        );
                    }
                    for records in scans {
                        for record in records {
                            {
                                let mut state = me.inner.state.lock();
                                state.track(None, &record);
                                if record.abandon_on_restart == Some(true) {
                                    state.abandoned.insert(record.id);
                                }
                                if let TaskState::Waiting {
                                    policy: JoinPolicy::FailFast,
                                    ..
                                } = &record.state
                                {
                                    state.fail_fast_checks.insert(record.id);
                                }
                            }
                            if let TaskState::Running { checkpoint } = &record.state {
                                tx.set_task(with_state(
                                    &record,
                                    TaskState::Pending {
                                        checkpoint: checkpoint.clone(),
                                    },
                                ))?;
                            }
                        }
                    }
                    Ok(())
                },
                context,
            )
            .await?;
        self.inner.state.lock().cascade_pending = true;
        self.schedule_reconcile();
        Ok(())
    }

    /// Enable scheduling. Idempotent; the kick does nothing once closing.
    pub fn resume(&self) {
        self.inner.state.lock().enabled = true;
        self.kick();
    }

    /// Signal every invocation and wait for them; writes nothing. Close calls this after every close listener has
    /// run, so waits a task holds end with the Session's reason, not as cancelled by its signal.
    pub async fn join(&self) {
        let invocations: Vec<Arc<Invocation>> = self
            .inner
            .state
            .lock()
            .invocations
            .values()
            .cloned()
            .collect();
        for invocation in &invocations {
            invocation.controller.abort("Harness is closing");
        }
        for invocation in invocations {
            invocation.done().await;
        }
    }

    /// Commit the abort mark, or settle a task that no registered definition can take as `orphaned` when nothing it
    /// owns is live, then join the run invocation seen on the line; the commit listener signalled it. A `completing`
    /// task is only marked. With `keep_restart`, as for an owner's own cleanup, a task abandoned after a restart keeps
    /// its mark and waits on.
    pub async fn abort(
        &self,
        id: TaskId,
        context: &Context,
        keep_restart: bool,
    ) -> Result<AbortTaskResult> {
        let me = self.clone();
        let (result, run) = self
            .inner
            .session
            .commit(
                move |tx| async move {
                    let current = tx
                        .task(id)
                        .await?
                        .ok_or_else(|| Error::msg(format!("Task {id} does not exist")))?;
                    if current.state.status() == TaskStatus::Terminal {
                        return Ok((AbortTaskResult::Terminal, None));
                    }
                    let invocation = me.inner.state.lock().invocations.get(&id).cloned();
                    // A restart-marked task has no run invocation; it only waits for its abort.
                    if keep_restart && current.abort_reason == Some(TaskAbortReason::Restart) {
                        return Ok((AbortTaskResult::Marked, None));
                    }
                    if invocation.is_none() && current.state.status() != TaskStatus::Completing {
                        me.load_chains(None, false).await?;
                        let has_owned =
                            me.inner
                                .state
                                .lock()
                                .has_owned_live(id, None, &HashSet::new());
                        if !has_owned {
                            let resolution = me.resolve(&current, &me.inner.registry.snapshot());
                            if let Resolution::Blocked { reason } = resolution {
                                me.terminate(
                                    &tx,
                                    &current,
                                    TaskOutcome::Orphaned {
                                        reason: reason.as_str().to_owned(),
                                    },
                                )
                                .await?;
                                return Ok((AbortTaskResult::Marked, None));
                            }
                        }
                    }
                    if !current.abort_requested || current.abort_reason.is_some() {
                        tx.set_task(with_abort_mark(&current, None))?;
                    }
                    let run = invocation.filter(|invocation| invocation.mode == Mode::Run);
                    Ok((AbortTaskResult::Marked, run))
                },
                context,
            )
            .await?;
        // The commit listener signalled the run; join it. A run that ignores its signal can outlive a failed
        // Session, which ends the wait instead.
        if let Some(run) = run {
            let failed = self.inner.session.failed();
            let joined = await_with_context(
                async {
                    tokio::select! {
                        _ = run.done() => Ok(()),
                        error = failed => Err(error),
                    }
                },
                context,
            )
            .await
            .map_err(Error::Aborted)?;
            joined?;
        }
        Ok(result)
    }

    /// Resolve with the task's terminal record.
    pub fn wait_for_task(
        &self,
        id: TaskId,
        context: &Context,
    ) -> BoxFuture<'static, Result<TaskRecord>> {
        let me = self.clone();
        let context = context.clone();
        let found = self.inner.session.read_on_line(move |line| {
            async move {
                if me.inner.state.lock().closing {
                    return Err(closed_error(&me.inner.session));
                }
                if me.inner.state.lock().live.contains_key(&id) {
                    return Ok(me.inner.task_waiters.add(id, &context));
                }
                match line.storage().task(id, &context).await? {
                    Some(record) => Ok(futures::future::ready(Ok(record)).boxed()),
                    None => Err(Error::msg(format!("Task {id} does not exist"))),
                }
            }
            .boxed()
        });
        async move { found.await?.await }.boxed()
    }

    /// Resolve when ordinary traversal from the conversation, or from every ownerless conversation, reaches no live
    /// non-background task.
    pub fn wait_for_idle(
        &self,
        conversation_id: Option<ConversationId>,
        context: &Context,
    ) -> BoxFuture<'static, Result<()>> {
        if self.inner.state.lock().closing {
            return futures::future::ready(Err(closed_error(&self.inner.session))).boxed();
        }
        if self.inner.state.lock().idle(conversation_id) {
            return futures::future::ready(Ok(())).boxed();
        }
        self.schedule_reconcile();
        self.inner.idle_waiters.add(conversation_id, context)
    }

    /// `Conversation::abort`: in one commit, withdraw the queued inputs and mark every live non-background task that
    /// ordinary traversal from the conversation reaches; resolves once the scope is idle. With `background`,
    /// traversal crosses background boundaries, and the wait also covers every task it reached.
    pub async fn abort_conversation(
        &self,
        conversation_id: ConversationId,
        background: bool,
        context: &Context,
    ) -> Result<()> {
        let me = self.clone();
        let reached = self
            .inner
            .session
            .commit(
                move |tx| async move {
                    let queued = me.load_chains(None, true).await?;
                    let scope = Scope::Conversation(conversation_id);
                    let mut reached = Vec::new();
                    let below = {
                        let state = me.inner.state.lock();
                        state.below_live(
                            Up::Conversation(conversation_id),
                            background,
                            &|_| true,
                            None,
                        )
                    };
                    for live in below {
                        if live.background && !background {
                            continue;
                        }
                        reached.push(live.id);
                        if !live.abort_requested || live.abort_reason.is_some() {
                            tx.set_task(with_abort_mark(&live, None))?;
                        }
                    }
                    for id in queued {
                        let in_scope =
                            me.inner
                                .state
                                .lock()
                                .in_scope(Up::Conversation(id), scope, background);
                        if in_scope == Some(true) {
                            withdraw_queued_inputs(&tx, id).await?;
                        }
                    }
                    Ok(reached)
                },
                context,
            )
            .await?;
        if background {
            for id in reached {
                self.wait_for_task(id, context).await?;
            }
        }
        self.wait_for_idle(Some(conversation_id), context).await
    }

    // ─── Scheduling ────────────────────────────────────────────────────────

    fn observe(&self, publication: &CommitPublication) {
        let mut updated: Vec<TaskRecord> = Vec::new();
        let mut failed: Vec<TaskId> = Vec::new();
        let mut changed = false;
        let mut terminal: Vec<TaskRecord> = Vec::new();
        let mut run_signals: Vec<Arc<Invocation>> = Vec::new();
        {
            let mut state = self.inner.state.lock();
            // Edges first, so the tasks a commit creates in a new conversation hang from it.
            for change in &publication.changes {
                if let CommitChange::Conversation(record) = change {
                    if !state.edges.contains_key(&record.id) {
                        state
                            .edges
                            .insert(record.id, record.owner.as_ref().map(|owner| owner.task_id));
                        state.unresolved_conversations.remove(&record.id);
                        if let Some(owner) = &record.owner {
                            if !state.live.contains_key(&owner.task_id)
                                && !state.settled.contains_key(&owner.task_id)
                            {
                                state.unresolved_tasks.insert(owner.task_id);
                            }
                        }
                    }
                }
            }
            for change in &publication.changes {
                let CommitChange::Task(record) = change else {
                    continue;
                };
                changed = true;
                let previous = state.live.get(&record.id).cloned();
                if failed_outcome(record)
                    && previous
                        .as_ref()
                        .is_none_or(|previous| !failed_outcome(previous))
                {
                    failed.push(record.id);
                }
                state.track(previous.as_ref(), record);
                if is_terminal(record) {
                    state.failed_migrations.remove(&record.id);
                    state.fail_fast_checks.remove(&record.id);
                    terminal.push(record.clone());
                    continue;
                }
                if record.abort_requested
                    && !previous
                        .as_ref()
                        .is_some_and(|previous| previous.abort_requested)
                {
                    state.cascade_pending = true;
                    // Signal a run invocation of the newly marked task; its next step ends it.
                    if let Some(invocation) = state.invocations.get(&record.id) {
                        if invocation.mode == Mode::Run {
                            run_signals.push(invocation.clone());
                        }
                    }
                }
                // A request replacing a `restart` mark upgrades the marks of the work below.
                if previous
                    .as_ref()
                    .is_some_and(|previous| previous.abort_reason.is_some())
                    && record.abort_reason.is_none()
                {
                    state.cascade_pending = true;
                }
                let status = record.state.status();
                let was = previous.as_ref().map(|previous| previous.state.status());
                if status == TaskStatus::Completing
                    && was != Some(TaskStatus::Completing)
                    && cancellation_intent(record)
                {
                    state.cascade_pending = true;
                }
                if matches!(
                    record.state,
                    TaskState::Waiting {
                        policy: JoinPolicy::FailFast,
                        ..
                    }
                ) && was != Some(TaskStatus::Waiting)
                {
                    state.fail_fast_checks.insert(record.id);
                }
                if previous.is_none() {
                    updated.push(record.clone());
                }
            }
            for id in &failed {
                let waiters: Vec<TaskId> = state
                    .live
                    .values()
                    .filter(|candidate| {
                        matches!(&candidate.state, TaskState::Waiting { on, policy: JoinPolicy::FailFast, .. } if on.contains(id))
                    })
                    .map(|candidate| candidate.id)
                    .collect();
                for waiter in waiters {
                    state.fail_fast_checks.insert(waiter);
                }
            }
            for change in &publication.changes {
                // A queued input below a cancelled owner is withdrawn, even after its cascade.
                let CommitChange::Submission(submission) = change else {
                    continue;
                };
                if submission.status != SubmissionStatus::Queued
                    || submission.kind != crate::types::SubmissionKind::Input
                {
                    continue;
                }
                if state.intent.is_empty() {
                    continue;
                }
                let conversation = Up::Conversation(submission.conversation_id);
                if !state.edges.contains_key(&submission.conversation_id)
                    || state.below_cancelled(conversation)
                {
                    state.cascade_pending = true;
                }
            }
            for record in &updated {
                // Work created below a cancelled owner, even after its cascade, is aborted too.
                if !record.background
                    && !record.abort_requested
                    && state.below_cancelled(TaskNode::of(record).parent())
                {
                    state.cascade_pending = true;
                }
            }
        }
        for invocation in run_signals {
            invocation.controller.abort("Task abort requested");
        }
        for record in terminal {
            self.inner.task_waiters.resolve(&record.id, record.clone());
            // Its owner may finalize now.
            self.schedule_reconcile();
        }
        let need_reconcile = {
            let state = self.inner.state.lock();
            state.cascade_pending
                || !state.fail_fast_checks.is_empty()
                || !state.finalize_checks.is_empty()
        };
        if need_reconcile {
            self.schedule_reconcile();
        }
        if !changed {
            return;
        }
        self.settle_idle();
        self.kick();
    }

    /// `settings.context_retention_ms`, or 0 when the host's settings panic. Kept contexts are only a cache.
    fn context_retention_ms(&self) -> u64 {
        match std::panic::catch_unwind(AssertUnwindSafe(|| {
            (self.inner.settings)().context_retention_ms
        })) {
            Ok(ms) => ms,
            Err(_) => {
                (self.inner.report)(Error::msg("settings threw"));
                0
            }
        }
    }

    /// Resolve idle waiters, and drop each kept context whose conversation has been idle for the retention period.
    fn settle_idle(&self) {
        let keys = self.inner.idle_waiters.keys();
        for key in keys {
            if self.inner.state.lock().idle(key) {
                self.inner.idle_waiters.resolve(&key, ());
            }
        }
        let now = (self.inner.now)();
        let retention = self.context_retention_ms();
        let mut state = self.inner.state.lock();
        let ids: Vec<ConversationId> = state.contexts.keys().copied().collect();
        for conversation_id in ids {
            let idle = state.idle(Some(conversation_id));
            let Some(kept) = state.contexts.get_mut(&conversation_id) else {
                continue;
            };
            if kept
                .idle_since
                .is_some_and(|since| now.saturating_sub(since) >= retention)
            {
                state.contexts.remove(&conversation_id);
            } else if !idle {
                kept.idle_since = None;
            } else if retention > 0 {
                kept.idle_since.get_or_insert(now);
            } else {
                state.contexts.remove(&conversation_id);
            }
        }
    }

    fn schedule_reconcile(&self) {
        {
            let mut state = self.inner.state.lock();
            if state.reconcile_scheduled || state.closing {
                return;
            }
            let Ok(handle) = tokio::runtime::Handle::try_current() else {
                return;
            };
            state.reconcile_scheduled = true;
            let me = self.clone();
            handle.spawn(async move { me.reconcile().await });
        }
    }

    /// One commit that applies what committed records imply: abort marks below live owners with cancellation intent,
    /// `failFast` marks, withdrawn queued inputs below cancelled owners, and the final terminal record of every
    /// `completing` task whose ordinary owned work is gone. The durable records are the intent, so this also repairs
    /// whatever a crash left unapplied. Resolves idle waiters that the loaded edges decide.
    async fn reconcile(&self) {
        let (cascade, checks) = {
            let mut state = self.inner.state.lock();
            state.reconcile_scheduled = false;
            let cascade = std::mem::take(&mut state.cascade_pending);
            let checks: Vec<TaskId> = std::mem::take(&mut state.fail_fast_checks)
                .into_iter()
                .collect();
            (cascade, checks)
        };
        let me = self.clone();
        let result = self
            .inner
            .session
            .commit_with(
                move |tx| async move {
                    if me.inner.state.lock().closing {
                        return Ok(());
                    }
                    let queued = me.load_chains(None, cascade).await?;
                    // A cascade from an abandoned owner passes its `restart` reason on; any other intent marks, or
                    // upgrades a `restart` mark, as a request.
                    let mut marks: HashMap<TaskId, (TaskRecord, Option<TaskAbortReason>)> =
                        HashMap::new();
                    let mut mark = |record: &TaskRecord, reason: Option<TaskAbortReason>| {
                        if let Some((_, staged)) = marks.get(&record.id) {
                            if staged.is_none() {
                                return;
                            }
                        }
                        if record.abort_requested
                            && (record.abort_reason.is_none() || reason.is_some())
                        {
                            return;
                        }
                        marks.insert(record.id, (record.clone(), reason));
                    };
                    {
                        let state = me.inner.state.lock();
                        // Every live foreground task below a live owner with cancellation intent, which is its
                        // nearest one: a walk down from each owner with intent does not enter another.
                        for id in state.intent.iter() {
                            let Some(owner) = state.live.get(id) else {
                                continue;
                            };
                            let restart = owner.abort_reason == Some(TaskAbortReason::Restart)
                                && !failed_outcome(owner);
                            let below = state.below_live(
                                Up::Task(*id),
                                false,
                                &|candidate| !state.intent.contains(&candidate),
                                None,
                            );
                            for live in below {
                                if !live.background {
                                    mark(
                                        &live,
                                        if restart {
                                            Some(TaskAbortReason::Restart)
                                        } else {
                                            None
                                        },
                                    );
                                }
                            }
                        }
                    }
                    for id in checks {
                        let waiter = me.inner.state.lock().live.get(&id).cloned();
                        let Some(waiter) = waiter else {
                            continue;
                        };
                        let TaskState::Waiting { on, .. } = &waiter.state else {
                            continue;
                        };
                        if !me.any_failed(on).await? {
                            continue;
                        }
                        // Every other live task: the failed one keeps its own outcome.
                        for member in on {
                            let record = me.inner.state.lock().live.get(member).cloned();
                            if let Some(record) = record {
                                if !failed_outcome(&record) {
                                    mark(&record, None);
                                }
                            }
                        }
                    }
                    let mut ordered: Vec<(TaskRecord, Option<TaskAbortReason>)> =
                        marks.into_values().collect();
                    ordered.sort_by_key(|(record, _)| record.id);
                    for (record, reason) in ordered {
                        tx.set_task(with_abort_mark(&record, reason))?;
                    }
                    for id in queued {
                        let cancelled = me.inner.state.lock().below_cancelled(Up::Conversation(id));
                        if cancelled {
                            withdraw_queued_inputs(&tx, id).await?;
                        }
                    }
                    me.finalize(&tx).await
                },
                &self.inner.context,
                None,
            )
            .await;
        if let Err(error) = result {
            // No extension code runs in this commit: a throw is a storage failure, a host callback, or a bug. None
            // is fixed by running the pass again, so it fails the Session, which reports it.
            self.fail_session(error);
        }
        self.settle_idle();
    }

    /// Whether any of `ids` holds or ended with an outcome other than `completed`.
    async fn any_failed(&self, ids: &[TaskId]) -> Result<bool> {
        for id in ids {
            let live = self.inner.state.lock().live.get(id).cloned();
            let record = match live {
                Some(record) => Some(record),
                None => self.storage().task(*id, &self.inner.context).await?,
            };
            if record.as_ref().is_some_and(failed_outcome) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Write the terminal record of every `completing` task without live ordinary owned work. Finalizing one can
    /// free its owner, so this repeats over the commit's candidates until nothing changes. A held scheduler outcome
    /// gets its Harness cleanup here.
    async fn finalize(&self, tx: &Tx) -> Result<()> {
        let mut round: Vec<TaskId> = {
            let mut state = self.inner.state.lock();
            std::mem::take(&mut state.finalize_checks)
                .into_iter()
                .collect()
        };
        let mut done: HashSet<TaskId> = HashSet::new();
        let mut overlay = Overlay::of(tx);
        while !round.is_empty() {
            let mut next: BTreeSet<TaskId> = BTreeSet::new();
            for id in round {
                let record = {
                    let state = self.inner.state.lock();
                    state.live_record(id, Some(&overlay)).cloned()
                };
                let Some(record) = record else {
                    continue;
                };
                let TaskState::Completing { outcome } = &record.state else {
                    continue;
                };
                if done.contains(&id) {
                    continue;
                }
                if self
                    .inner
                    .state
                    .lock()
                    .has_owned_live(id, Some(&overlay), &done)
                {
                    continue;
                }
                let outcome = outcome.clone();
                let terminal = with_state(
                    &record,
                    TaskState::Terminal {
                        outcome: outcome.clone(),
                    },
                );
                tx.set_task(terminal.clone())?;
                overlay.tasks.insert(id, terminal);
                done.insert(id);
                // REMINDER: only the scheduler writes `faulted` and `orphaned`; their cleanup waits for this commit.
                if matches!(
                    outcome,
                    TaskOutcome::Faulted { .. } | TaskOutcome::Orphaned { .. }
                ) {
                    settle_scheduler_outcome(tx, &record, &outcome).await?;
                }
                let above = {
                    let state = self.inner.state.lock();
                    state.nearest_live_above(&TaskNode::of(&record), Some(&overlay))
                };
                if let Some(above) = above {
                    if above.state.status() == TaskStatus::Completing {
                        next.insert(above.id);
                    }
                }
            }
            round = next.into_iter().collect();
        }
        Ok(())
    }

    /// Load the owner chains of the tasks and conversations still unresolved, on the Session line. With `queued`,
    /// also the chain of every conversation with queued inputs, which it returns. Reads committed Storage directly,
    /// so it may run inside a commit callback.
    async fn load_chains(
        &self,
        overlay: Option<&Overlay>,
        queued: bool,
    ) -> Result<Vec<ConversationId>> {
        if let Some(overlay) = overlay {
            let mut state = self.inner.state.lock();
            for record in overlay.tasks.values() {
                let node = TaskNode::of(record);
                match node.parent() {
                    Up::Task(id) => {
                        if !overlay.tasks.contains_key(&id)
                            && !state.live.contains_key(&id)
                            && !state.settled.contains_key(&id)
                        {
                            state.unresolved_tasks.insert(id);
                        }
                    }
                    Up::Conversation(id) => {
                        if !overlay.edges.contains_key(&id) && !state.edges.contains_key(&id) {
                            state.unresolved_conversations.insert(id);
                        }
                    }
                }
            }
        }
        let mut conversations = Vec::new();
        if queued {
            let submissions = scan_all(|cursor| {
                let query = SubmissionQuery {
                    status: Some(SubmissionStatus::Queued),
                    ..Default::default()
                };
                async move {
                    self.storage()
                        .scan_submissions(
                            &query,
                            SCAN_PAGE_SIZE,
                            cursor.as_ref(),
                            &self.inner.context,
                        )
                        .await
                }
            })
            .await?;
            let mut seen = BTreeSet::new();
            for submission in submissions {
                if submission.kind == crate::types::SubmissionKind::Input
                    && seen.insert(submission.conversation_id)
                {
                    conversations.push(submission.conversation_id);
                }
            }
            let mut state = self.inner.state.lock();
            for id in &conversations {
                if !state.edges.contains_key(id) {
                    state.unresolved_conversations.insert(*id);
                }
            }
        }
        loop {
            let (task, conversation) = {
                let mut state = self.inner.state.lock();
                let task = state.unresolved_tasks.pop_first();
                let conversation = if task.is_none() {
                    state.unresolved_conversations.pop_first()
                } else {
                    None
                };
                (task, conversation)
            };
            if let Some(id) = task {
                if self.inner.state.lock().live.contains_key(&id)
                    || self.inner.state.lock().settled.contains_key(&id)
                {
                    continue;
                }
                let Some(record) = self.storage().task(id, &self.inner.context).await? else {
                    continue;
                };
                let node = TaskNode::of(&record);
                let mut state = self.inner.state.lock();
                if is_terminal(&record) {
                    state.settled.insert(id, node.clone());
                } else {
                    state.live.insert(id, record);
                }
                state.note_unresolved(&node);
                state.cascade_pending = true;
                drop(state);
                self.schedule_reconcile();
                continue;
            }
            if let Some(id) = conversation {
                if self.inner.state.lock().edges.contains_key(&id) {
                    continue;
                }
                let record = self.storage().conversation(id, &self.inner.context).await?;
                let owner = record.and_then(|record| record.owner.map(|owner| owner.task_id));
                let mut state = self.inner.state.lock();
                state.edges.insert(id, owner);
                if let Some(owner) = owner {
                    if !state.live.contains_key(&owner) && !state.settled.contains_key(&owner) {
                        state.unresolved_tasks.insert(owner);
                    }
                }
                state.cascade_pending = true;
                drop(state);
                self.schedule_reconcile();
                continue;
            }
            break;
        }
        Ok(conversations)
    }

    /// Fail the Session, which reports it, for a failure in one of the scheduler's own commits; ignored once closing.
    fn fail_session(&self, error: Error) {
        if !self.inner.state.lock().closing {
            self.inner.session.fail(error);
        }
    }

    /// Close listener: runs synchronously once admission is sealed, before `join()`, or when the Session fails.
    fn seal(&self) {
        let unsubscribe = {
            let mut state = self.inner.state.lock();
            state.closing = true;
            state.contexts.clear();
            state.unsubscribe_registry.take()
        };
        if let Some(unsubscribe) = unsubscribe {
            unsubscribe();
        }
        let error = closed_error(&self.inner.session);
        self.inner.task_waiters.reject_all(error.clone());
        self.inner.idle_waiters.reject_all(error);
    }

    fn kick(&self) {
        {
            let mut state = self.inner.state.lock();
            state.dirty = true;
            if state.draining || !state.enabled || state.closing {
                return;
            }
            let Ok(handle) = tokio::runtime::Handle::try_current() else {
                return;
            };
            state.draining = true;
            let me = self.clone();
            handle.spawn(async move { me.drain().await });
        }
    }

    async fn drain(&self) {
        loop {
            {
                let mut state = self.inner.state.lock();
                if !(state.dirty && state.enabled && !state.closing) {
                    break;
                }
                state.dirty = false;
            }
            match self.reserve().await {
                Ok(reservations) => {
                    for reservation in reservations {
                        self.start(reservation);
                    }
                }
                Err(error) => {
                    // As in `reconcile`: the reservation commit runs no extension code.
                    self.fail_session(error);
                    break;
                }
            }
        }
        let redo = {
            let mut state = self.inner.state.lock();
            state.draining = false;
            state.dirty
        };
        // A wakeup that arrived after the loop's last check still needs its pass.
        if redo {
            self.kick();
        }
    }

    /// Reserve every eligible task in one commit; orphan abort-marked tasks no definition can take, unless abandoned
    /// after a restart. The first pass after open only abort-marks the abandoned tasks, so later passes see the marks.
    async fn reserve(&self) -> Result<Vec<Reservation>> {
        let created: Arc<Mutex<Vec<Reservation>>> = Arc::new(Mutex::new(Vec::new()));
        let me = self.clone();
        let collected = created.clone();
        let result = self
            .inner
            .session
            .commit_with(
                move |tx| async move {
                    {
                        let state = me.inner.state.lock();
                        if !state.enabled || state.closing {
                            return Ok(Vec::new());
                        }
                    }
                    let abandoned: Vec<TaskId> =
                        me.inner.state.lock().abandoned.iter().copied().collect();
                    for id in &abandoned {
                        let record = me.inner.state.lock().live.get(id).cloned();
                        if let Some(record) = record {
                            if !record.abort_requested {
                                tx.set_task(with_abort_mark(
                                    &record,
                                    Some(TaskAbortReason::Restart),
                                ))?;
                            }
                        }
                    }
                    if !abandoned.is_empty() {
                        return Ok(abandoned);
                    }
                    me.load_chains(None, false).await?;
                    // Taken once per pass, and only when some task is a candidate.
                    let mut snapshot: Option<RegistrySnapshot> = None;
                    let candidates: Vec<TaskId> =
                        me.inner.state.lock().runnable.iter().copied().collect();
                    for id in candidates {
                        let record = me.inner.state.lock().live.get(&id).cloned();
                        let Some(record) = record else {
                            me.inner.state.lock().runnable.remove(&id);
                            continue;
                        };
                        if record.state.status() == TaskStatus::Completing
                            || me.inner.state.lock().invocations.contains_key(&id)
                        {
                            me.inner.state.lock().runnable.remove(&id);
                            continue;
                        }
                        // It returns once what it waits for ends, its record changes, or the work below it ends.
                        if !me.waiting_on(&record, true).is_empty() {
                            me.inner.state.lock().runnable.remove(&id);
                            continue;
                        }
                        let mode = if record.abort_requested {
                            Mode::Abort
                        } else {
                            Mode::Run
                        };
                        // Work below an owner with cancellation intent waits for its cascade mark instead of running
                        // a phase; schedule the cascade, which may not have run yet.
                        if mode == Mode::Run && !record.background {
                            let cancelled = me
                                .inner
                                .state
                                .lock()
                                .below_cancelled(TaskNode::of(&record).parent());
                            if cancelled {
                                me.inner.state.lock().cascade_pending = true;
                                me.schedule_reconcile();
                                continue;
                            }
                        }
                        let snapshot = snapshot
                            .get_or_insert_with(|| me.inner.registry.snapshot())
                            .clone();
                        match me.resolve(&record, &snapshot) {
                            Resolution::Blocked { reason } => {
                                // An abandoned task waits for its definition, so its abort handler can clean up.
                                if mode == Mode::Abort && record.abort_reason.is_none() {
                                    me.terminate(
                                        &tx,
                                        &record,
                                        TaskOutcome::Orphaned {
                                            reason: reason.as_str().to_owned(),
                                        },
                                    )
                                    .await?;
                                }
                                continue;
                            }
                            Resolution::Ready {
                                task,
                                record: resolved,
                            } => {
                                if resolved != record
                                    || record.state.status() != TaskStatus::Running
                                {
                                    let checkpoint = checkpoint_value(&resolved);
                                    tx.set_task(with_state(
                                        &resolved,
                                        TaskState::Running { checkpoint },
                                    ))?;
                                }
                                // Registered on the line, so marks and later reservations see it and close joins it;
                                // `end` makes it a candidate again.
                                me.inner.state.lock().runnable.remove(&id);
                                let invocation = me.create_invocation(&record, mode);
                                collected.lock().push(Reservation {
                                    invocation,
                                    task,
                                    snapshot,
                                });
                            }
                        }
                    }
                    Ok(Vec::new())
                },
                &self.inner.context,
                None,
            )
            .await;
        match result {
            Err(error) => {
                for reservation in created.lock().drain(..) {
                    let invocation = reservation.invocation;
                    {
                        let mut state = self.inner.state.lock();
                        state.invocations.remove(&invocation.task_id);
                        state.runnable.insert(invocation.task_id);
                    }
                    invocation.finish();
                }
                Err(error)
            }
            Ok(abandoned) => {
                // Marked, or already marked or gone: done with them. Reserve again, now seeing the marks.
                if !abandoned.is_empty() {
                    let mut state = self.inner.state.lock();
                    for id in abandoned {
                        state.abandoned.remove(&id);
                    }
                    state.dirty = true;
                }
                let reservations = std::mem::take(&mut *created.lock());
                Ok(reservations)
            }
        }
    }

    /// Live tasks a task waits for before its next invocation: its live ordinary owned work when abort-marked, since
    /// abort runs bottom-up, otherwise the live part of the `on` of a wait.
    fn waiting_on(&self, record: &TaskRecord, first: bool) -> Vec<TaskId> {
        let state = self.inner.state.lock();
        if record.abort_requested {
            let mut owned = state.owned_live(record.id, None, &HashSet::new());
            if first {
                owned.truncate(1);
            }
            return owned;
        }
        let TaskState::Waiting { on, .. } = &record.state else {
            return Vec::new();
        };
        let live = on.iter().filter(|id| state.live.contains_key(id)).copied();
        if first {
            live.take(1).collect()
        } else {
            live.collect()
        }
    }

    /// Resolve the record's definition by kind, migrating an older stored version.
    fn resolve(&self, record: &TaskRecord, snapshot: &RegistrySnapshot) -> Resolution {
        match self.fit(record, snapshot.task(&record.kind)) {
            Fit::Blocked { reason, .. } => Resolution::Blocked { reason },
            Fit::Fits {
                task,
                migrates: false,
            } => Resolution::Ready {
                task,
                record: record.clone(),
            },
            Fit::Fits {
                task,
                migrates: true,
            } => {
                let Some(migrate) = task.definition.migrate.clone() else {
                    let error = missing_migration(record, &task);
                    self.inner
                        .state
                        .lock()
                        .failed_migrations
                        .insert(record.id, (task, error.to_string()));
                    (self.inner.report)(error);
                    return Resolution::Blocked {
                        reason: BlockedReason::MigrationFailed,
                    };
                };
                let checkpoint = checkpoint_value(record);
                match migrate(&record.input, &checkpoint, record.version) {
                    Ok((input, checkpoint)) => {
                        let mut migrated = record.clone();
                        migrated.version = task.definition.version;
                        migrated.input = input;
                        migrated.state = match &record.state {
                            TaskState::Waiting { on, policy, .. } => TaskState::Waiting {
                                checkpoint,
                                on: on.clone(),
                                policy: *policy,
                            },
                            TaskState::Running { .. } => TaskState::Running { checkpoint },
                            _ => TaskState::Pending { checkpoint },
                        };
                        Resolution::Ready {
                            task,
                            record: migrated,
                        }
                    }
                    Err(error) => {
                        self.inner
                            .state
                            .lock()
                            .failed_migrations
                            .insert(record.id, (task, error.to_string()));
                        (self.inner.report)(error);
                        Resolution::Blocked {
                            reason: BlockedReason::MigrationFailed,
                        }
                    }
                }
            }
        }
    }

    fn fit(&self, record: &TaskRecord, task: Option<Task>) -> Fit {
        let Some(task) = task else {
            return Fit::Blocked {
                reason: BlockedReason::MissingTask,
                error: None,
            };
        };
        let version = task.definition.version;
        if version == record.version {
            return Fit::Fits {
                task,
                migrates: false,
            };
        }
        if version < record.version {
            return Fit::Blocked {
                reason: BlockedReason::TaskTooOld,
                error: None,
            };
        }
        if let Some((failed, error)) = self.inner.state.lock().failed_migrations.get(&record.id) {
            if failed.same(&task) {
                return Fit::Blocked {
                    reason: BlockedReason::MigrationFailed,
                    error: Some(error.clone()),
                };
            }
        }
        Fit::Fits {
            task,
            migrates: true,
        }
    }

    /// Scheduling state and every live task with its derived state, read on the Session line. Runs no task code.
    pub async fn inspect(
        &self,
        snapshot: &RegistrySnapshot,
    ) -> Result<(Scheduling, Vec<TaskInspection>)> {
        self.load_chains(None, false).await?;
        let records: Vec<TaskRecord> = {
            let state = self.inner.state.lock();
            let mut records: Vec<TaskRecord> = state.live.values().cloned().collect();
            records.sort_by_key(|record| record.id);
            records
        };
        let tasks = records
            .into_iter()
            .map(|record| {
                let state = self.inspect_task(&record, snapshot);
                TaskInspection { record, state }
            })
            .collect();
        let state = self.inner.state.lock();
        let scheduling = if state.closing {
            Scheduling::Closing
        } else if state.enabled {
            Scheduling::Running
        } else {
            Scheduling::Paused
        };
        Ok((scheduling, tasks))
    }

    fn inspect_task(
        &self,
        record: &TaskRecord,
        snapshot: &RegistrySnapshot,
    ) -> TaskInspectionState {
        if self.inner.state.lock().invocations.contains_key(&record.id) {
            return TaskInspectionState::Running;
        }
        if record.state.status() == TaskStatus::Completing {
            return TaskInspectionState::Completing;
        }
        let on = self.waiting_on(record, false);
        if !on.is_empty() {
            return TaskInspectionState::Waiting { on };
        }
        match self.fit(record, snapshot.task(&record.kind)) {
            Fit::Blocked { reason, error } => TaskInspectionState::Blocked { reason, error },
            Fit::Fits { task, migrates } => {
                if migrates && task.definition.migrate.is_none() {
                    return TaskInspectionState::Blocked {
                        reason: BlockedReason::MigrationFailed,
                        error: Some(missing_migration(record, &task).to_string()),
                    };
                }
                TaskInspectionState::Ready { migrates }
            }
        }
    }

    fn create_invocation(&self, record: &TaskRecord, mode: Mode) -> Arc<Invocation> {
        let controller = AbortController::new();
        let invocation = Arc::new(Invocation {
            task_id: record.id,
            conversation_id: record.conversation_id,
            mode,
            context: with_abort_signal(controller.signal(), &self.inner.context),
            controller,
            ended: AtomicBool::new(false),
            done: watch::channel(false).0,
        });
        self.inner
            .state
            .lock()
            .invocations
            .insert(record.id, invocation.clone());
        invocation
    }

    fn start(&self, reservation: Reservation) {
        let me = self.clone();
        let invocation = reservation.invocation.clone();
        tokio::spawn(async move {
            let outcome = AssertUnwindSafe(async {
                match invocation.mode {
                    Mode::Run => me.run(reservation).await,
                    Mode::Abort => me.run_abort(reservation).await,
                }
            })
            .catch_unwind()
            .await;
            if outcome.is_err() {
                (me.inner.report)(Error::msg(format!(
                    "Task {} invocation panicked",
                    invocation.task_id
                )));
            }
            me.end(&invocation);
            invocation.finish();
            me.kick();
        });
    }

    /// Run phase handlers, each preceded by a step that decides on the line whether the invocation continues.
    async fn run(&self, reservation: Reservation) -> Result<()> {
        let invocation = reservation.invocation.clone();
        let phase = Arc::new(Phase::new(
            reservation.snapshot.clone(),
            reservation.task.clone(),
        ));
        let runtime = TaskRuntime::new(self.clone(), invocation.clone(), phase.clone());
        let state = Arc::new(Mutex::new(RunState {
            reported: Reported::Unset,
        }));
        let mut previous: Option<PhaseResult> = None;
        loop {
            let me = self.clone();
            let phase_for_step = phase.clone();
            let previous_for_step = previous.clone();
            let state_for_step = state.clone();
            let current = self
                .step(&invocation, move |tx, current| {
                    me.decide(
                        tx,
                        current,
                        previous_for_step.as_ref(),
                        &phase_for_step,
                        &state_for_step,
                    )
                })
                .await;
            // Close may seal between the decision and dispatch.
            let Some(current) = current else {
                return Ok(());
            };
            if self.inner.state.lock().closing {
                return Ok(());
            }
            let checkpoint = checkpoint_value(&current);
            // Each phase handler resolves its agent afresh, at first use.
            phase.reset_agent();
            let name = checkpoint
                .get("phase")
                .and_then(|phase| phase.as_str())
                .unwrap_or("")
                .to_owned();
            let task = phase.task();
            let handler = task.definition.phases.get(&name).cloned();
            let result = match handler {
                Some(handler) => {
                    match AssertUnwindSafe(handler(
                        current,
                        runtime.clone(),
                        invocation.context.clone(),
                    ))
                    .catch_unwind()
                    .await
                    {
                        Ok(result) => result,
                        Err(_) => Err(Error::msg("Task phase panicked")),
                    }
                }
                None => Err(Error::msg(format!(
                    "Task {} has no phase {name}",
                    invocation.task_id
                ))),
            };
            previous = Some(PhaseResult {
                checkpoint,
                failure: result.err(),
            });
        }
    }

    /// Precedence rules for a run invocation, on the line. Rules 1 (terminal, `completing`, or `waiting`) and 2
    /// (closing) are applied by `step`. Returns whether the invocation continues with the next phase.
    fn decide(
        &self,
        tx: &Tx,
        current: &TaskRecord,
        previous: Option<&PhaseResult>,
        phase: &Arc<Phase>,
        state: &Arc<Mutex<RunState>>,
    ) -> Result<Decision> {
        // 3. abort mark: end; a fresh abort invocation starts once the task's ordinary owned work is gone.
        if current.abort_requested {
            return Ok(Decision::End);
        }
        // An owner's cancellation intent ends it too, before its cascade marks it; reservation then holds it back.
        if !current.background {
            let cancelled = self
                .inner
                .state
                .lock()
                .below_cancelled(TaskNode::of(current).parent());
            if cancelled {
                self.inner.state.lock().cascade_pending = true;
                self.schedule_reconcile();
                return Ok(Decision::End);
            }
        }
        let Some(previous) = previous else {
            return Ok(Decision::Continue);
        };
        // 4. uncaught error.
        if let Some(error) = &previous.failure {
            return Ok(Decision::Fault(error.clone()));
        }
        // 6. no durable progress.
        if checkpoint_value(current) == previous.checkpoint {
            let name = previous
                .checkpoint
                .get("phase")
                .and_then(|phase| phase.as_str())
                .unwrap_or("");
            return Ok(Decision::Fault(Error::msg(format!(
                "Task {} phase {name} returned without durable progress",
                current.kind
            ))));
        }
        // 5. progress: refresh the snapshot; hand over to a replacement definition that can take the task.
        let snapshot = self.inner.registry.snapshot();
        phase.set_snapshot(snapshot.clone());
        let next = snapshot.task(&current.kind);
        let task = phase.task();
        let replaced = match &next {
            Some(next) => !next.same(&task),
            None => true,
        };
        if replaced {
            if let Some(next) = &next {
                if can_reserve(next, current) {
                    let checkpoint = checkpoint_value(current);
                    tx.set_task(with_state(current, TaskState::Pending { checkpoint }))?;
                    return Ok(Decision::End);
                }
            }
            let mut run_state = state.lock();
            let already = match (&run_state.reported, &next) {
                (Reported::Unset, _) => false,
                (Reported::Missing, None) => true,
                (Reported::Task(reported), Some(next)) => reported.same(next),
                _ => false,
            };
            if !already {
                run_state.reported = match &next {
                    Some(next) => Reported::Task(next.clone()),
                    None => Reported::Missing,
                };
                let cause = if next.is_none() {
                    "missing_task"
                } else {
                    "incompatible_task"
                };
                (self.inner.report)(Error::msg(format!(
                    "Task {} keeps running under its old {} definition ({cause})",
                    current.id, current.kind
                )));
            }
        }
        Ok(Decision::Continue)
    }

    /// Run the abort handler once; rules 1, 2, and 4 apply, and returning without an outcome faults.
    async fn run_abort(&self, reservation: Reservation) -> Result<()> {
        let invocation = reservation.invocation.clone();
        let current = self
            .inner
            .state
            .lock()
            .live
            .get(&invocation.task_id)
            .cloned();
        let Some(current) = current else {
            return Ok(());
        };
        if self.inner.state.lock().closing {
            return Ok(());
        }
        let phase = Arc::new(Phase::new(
            reservation.snapshot.clone(),
            reservation.task.clone(),
        ));
        let runtime = TaskRuntime::new(self.clone(), invocation.clone(), phase);
        let abort = reservation.task.definition.abort.clone();
        let failure = match AssertUnwindSafe(abort(current, runtime, invocation.context.clone()))
            .catch_unwind()
            .await
        {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error),
            Err(_) => Some(Error::msg("Abort handler panicked")),
        };
        let message = format!(
            "Abort handler of task {} returned without a terminal outcome",
            invocation.task_id
        );
        let fault = failure.unwrap_or_else(|| Error::msg(message));
        self.step(&invocation, move |_, _| Ok(Decision::Fault(fault.clone())))
            .await;
        Ok(())
    }

    /// One synchronous decision on the Session line. A task that is no longer running (rule 1) or a closing Harness
    /// (rule 2) ends the invocation without a write; otherwise `decide` may stage a write and returns whether the
    /// invocation continues. Ending happens inside the callback, before a fault's Harness cleanup. A rejected step,
    /// such as admission after close, also ends the invocation.
    async fn step<D>(&self, invocation: &Arc<Invocation>, decide: D) -> Option<TaskRecord>
    where
        D: FnOnce(&Tx, &TaskRecord) -> Result<Decision> + Send + 'static,
    {
        let me = self.clone();
        let inv = invocation.clone();
        let result = self
            .inner
            .session
            .commit_with(
                move |tx| async move {
                    let found = me.inner.state.lock().live.get(&inv.task_id).cloned();
                    let current =
                        found.filter(|record| record.state.status() == TaskStatus::Running);
                    let closing = me.inner.state.lock().closing;
                    let decision = match (&current, closing) {
                        (Some(current), false) => decide(&tx, current)?,
                        _ => Decision::End,
                    };
                    match decision {
                        Decision::Continue => Ok(current),
                        Decision::End => {
                            me.end(&inv);
                            Ok(None)
                        }
                        Decision::Fault(error) => {
                            me.end(&inv);
                            if let Some(current) = current {
                                let message = error.to_string();
                                me.terminate(
                                    &tx,
                                    &current,
                                    TaskOutcome::Faulted {
                                        error: TaskOutcomeError {
                                            message,
                                            detail: None,
                                        },
                                    },
                                )
                                .await?;
                            }
                            Ok(None)
                        }
                    }
                },
                &self.inner.context,
                None,
            )
            .await;
        match result {
            Ok(current) => current,
            Err(error) => {
                // The step writes the scheduler's own decision, a fault or a terminal record; a failure there would
                // otherwise leave the task running, to be reserved and run again.
                self.end(invocation);
                self.fail_session(error);
                None
            }
        }
    }

    /// Write an outcome the scheduler decided. While the task's ordinary owned work is live it holds as
    /// `completing` and its Harness cleanup waits for the final commit; otherwise it is terminal with its cleanup.
    async fn terminate(&self, tx: &Tx, record: &TaskRecord, outcome: TaskOutcome) -> Result<()> {
        let overlay = Overlay::of(tx);
        self.load_chains(Some(&overlay), false).await?;
        let owned =
            self.inner
                .state
                .lock()
                .has_owned_live(record.id, Some(&overlay), &HashSet::new());
        if owned {
            tx.set_task(with_state(record, TaskState::Completing { outcome }))?;
            return Ok(());
        }
        tx.set_task(with_state(
            record,
            TaskState::Terminal {
                outcome: outcome.clone(),
            },
        ))?;
        settle_scheduler_outcome(tx, record, &outcome).await
    }

    /// Replace a running task's state with what it committed. A terminal state holds as `completing` while ordinary
    /// owned work is live, judged on the commit's candidates, so work the same commit creates below the task counts.
    /// A wait is validated first.
    pub(crate) async fn commit_state(
        &self,
        tx: &Tx,
        invocation: &Invocation,
        current: &TaskRecord,
        next: NextTaskState,
    ) -> Result<()> {
        match next {
            NextTaskState::Waiting {
                checkpoint,
                on,
                policy,
            } => {
                self.validate_wait(tx, invocation, current, &on, policy)
                    .await?;
                tx.set_task(with_state(
                    current,
                    TaskState::Waiting {
                        checkpoint,
                        on,
                        policy,
                    },
                ))
            }
            NextTaskState::Running { checkpoint } => {
                tx.set_task(with_state(current, TaskState::Running { checkpoint }))
            }
            NextTaskState::Terminal { outcome } => {
                let overlay = Overlay::of(tx);
                self.load_chains(Some(&overlay), false).await?;
                if self.inner.state.lock().has_owned_live(
                    current.id,
                    Some(&overlay),
                    &HashSet::new(),
                ) {
                    return tx.set_task(with_state(current, TaskState::Completing { outcome }));
                }
                tx.set_task(with_state(current, TaskState::Terminal { outcome }))
            }
        }
    }

    /// A wait names existing tasks, and `failFast` only tasks the waiter owns. It may not close a cycle in the
    /// wait-for graph, whose edges run from each task to what it waits on and to its live ordinary owned work;
    /// waiting on itself or on an owner holding it are the shortest such cycles. An abort handler cannot wait.
    async fn validate_wait(
        &self,
        tx: &Tx,
        invocation: &Invocation,
        current: &TaskRecord,
        on: &[TaskId],
        policy: JoinPolicy,
    ) -> Result<()> {
        if invocation.mode == Mode::Abort {
            return Err(Error::msg(format!(
                "Abort handler of task {} cannot wait",
                current.id
            )));
        }
        let overlay = Overlay::of(tx);
        let mut targets = Vec::new();
        for id in on {
            let member = {
                let staged = overlay
                    .tasks
                    .get(id)
                    .cloned()
                    .or_else(|| self.inner.state.lock().live.get(id).cloned());
                match staged {
                    Some(record) => Some(record),
                    None => self.storage().task(*id, &self.inner.context).await?,
                }
            };
            let Some(member) = member else {
                return Err(Error::msg(format!("Task {id} does not exist")));
            };
            if policy == JoinPolicy::FailFast && member.owner != Some(current.id) {
                return Err(Error::msg(format!(
                    "Task {} can wait failFast only on tasks it owns; {id} is not one",
                    current.id
                )));
            }
            // A live child already holds the waiter (task-owned tasks are never background): waiting on it adds no
            // edge. A terminal task has no edges.
            if !is_terminal(&member) && member.owner != Some(current.id) {
                targets.push(*id);
            }
        }
        if targets.is_empty() {
            return Ok(());
        }
        if let Some(cycle) = self.wait_cycle(current.id, &targets, &overlay).await? {
            let path: Vec<String> = std::iter::once(current.id)
                .chain(cycle.iter().copied())
                .map(|id| id.to_string())
                .collect();
            return Err(Error::msg(format!(
                "Task {} cannot wait on {}: {} is a wait cycle",
                current.id,
                cycle[0],
                path.join(" -> ")
            )));
        }
        Ok(())
    }

    /// The path from a member of `on` back to `task` in the wait-for graph, if the wait would close a cycle. An edge
    /// X -> Y means X cannot settle before Y: Y is in the `on` of waiting X that is not abort-marked, or Y is live
    /// ordinary owned work of X, which holds X as `completing`.
    async fn wait_cycle(
        &self,
        task: TaskId,
        on: &[TaskId],
        overlay: &Overlay,
    ) -> Result<Option<Vec<TaskId>>> {
        // Owned work is found by walks down, which need the chains of every live task loaded.
        self.load_chains(Some(overlay), false).await?;
        let mut from: HashMap<TaskId, Option<TaskId>> = HashMap::new();
        let mut walked: HashSet<TaskId> = HashSet::new();
        let mut pending: Vec<TaskId> = Vec::new();
        let reach = |id: TaskId,
                     via: Option<TaskId>,
                     from: &mut HashMap<TaskId, Option<TaskId>>,
                     pending: &mut Vec<TaskId>| {
            if from.contains_key(&id) {
                return;
            }
            from.insert(id, via);
            pending.push(id);
        };
        for id in on {
            reach(*id, None, &mut from, &mut pending);
        }
        while let Some(id) = pending.pop() {
            if id == task {
                let mut steps = Vec::new();
                let mut at = Some(id);
                while let Some(step) = at {
                    steps.insert(0, step);
                    at = from.get(&step).copied().flatten();
                }
                return Ok(Some(steps));
            }
            let (record, below) = {
                let state = self.inner.state.lock();
                let record = state.live_record(id, Some(overlay)).cloned();
                let below = if walked.contains(&id) {
                    Vec::new()
                } else {
                    state.below_live(
                        Up::Task(id),
                        false,
                        &|candidate| !walked.contains(&candidate),
                        Some(overlay),
                    )
                };
                (record, below)
            };
            let Some(record) = record else {
                continue;
            };
            if is_terminal(&record) {
                continue;
            }
            // An abort-marked task waits only for its owned work, as abort runs bottom-up.
            if let TaskState::Waiting { on: members, .. } = &record.state {
                if !record.abort_requested {
                    for member in members {
                        reach(*member, Some(id), &mut from, &mut pending);
                    }
                }
            }
            if walked.contains(&id) {
                continue;
            }
            walked.insert(id);
            // Below a walked task the walk does not go again: its own walk covered what lies below it.
            let mut found = Vec::new();
            for live in below {
                if live.background {
                    continue;
                }
                found.push(live.id);
                reach(live.id, Some(id), &mut from, &mut pending);
            }
            for below in found {
                walked.insert(below);
            }
        }
        Ok(None)
    }

    /// End an invocation: its runtime operations reject from now on, its signal aborts, and its task is free.
    pub(crate) fn end(&self, invocation: &Arc<Invocation>) {
        if invocation.ended.swap(true, Ordering::AcqRel) {
            return;
        }
        {
            let mut state = self.inner.state.lock();
            if state
                .invocations
                .get(&invocation.task_id)
                .is_some_and(|current| Arc::ptr_eq(current, invocation))
            {
                state.invocations.remove(&invocation.task_id);
                if state.live.contains_key(&invocation.task_id) {
                    state.runnable.insert(invocation.task_id);
                }
            }
        }
        // Pending waits bound to the invocation, such as a tool's wait_for_task(), reject with it.
        invocation
            .controller
            .abort(invocation.ended_error().to_string());
    }

    // ─── runtime support ─────────────────────────────────────────────────────

    pub(crate) fn live_record_of(&self, id: TaskId) -> Option<TaskRecord> {
        self.inner.state.lock().live.get(&id).cloned()
    }

    pub(crate) fn is_closing(&self) -> bool {
        self.inner.state.lock().closing
    }

    pub(crate) fn owned_records(&self, owner: TaskId) -> Vec<TaskRecord> {
        let state = self.inner.state.lock();
        let mut owned: Vec<TaskRecord> = state
            .live
            .values()
            .filter(|record| record.owner == Some(owner))
            .cloned()
            .collect();
        owned.sort_by_key(|record| record.id);
        owned
    }

    pub(crate) fn kept_context(&self, conversation_id: ConversationId) -> Option<ContextRange> {
        self.inner
            .state
            .lock()
            .contexts
            .get(&conversation_id)
            .map(|kept| kept.range.clone())
    }

    /// Keep a range read through a runtime unless the invocation ended or a newer one is kept already.
    pub(crate) fn keep_context(
        &self,
        conversation_id: ConversationId,
        range: ContextRange,
        invocation: &Invocation,
    ) {
        let retention = self.context_retention_ms();
        let now = (self.inner.now)();
        let mut state = self.inner.state.lock();
        if state.closing || invocation.is_ended() {
            return;
        }
        if state
            .contexts
            .get(&conversation_id)
            .is_some_and(|kept| kept.range.bounds.tail > range.bounds.tail)
        {
            return;
        }
        // A read of another, idle conversation starts or continues its retention period.
        if !state.idle(Some(conversation_id)) {
            state.contexts.insert(
                conversation_id,
                KeptContext {
                    range,
                    idle_since: None,
                },
            );
        } else if retention > 0 {
            let since = state
                .contexts
                .get(&conversation_id)
                .and_then(|kept| kept.idle_since)
                .unwrap_or(now);
            state.contexts.insert(
                conversation_id,
                KeptContext {
                    range,
                    idle_since: Some(since),
                },
            );
        }
    }

    /// Commit after rereading the task on the line and gating the invocation.
    pub(crate) fn gated<T, F, Fut>(
        &self,
        invocation: &Arc<Invocation>,
        change: F,
        context: &Context,
    ) -> BoxFuture<'static, Result<T>>
    where
        T: Send + 'static,
        F: FnOnce(Tx, TaskRecord) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        if invocation.is_ended() {
            return futures::future::ready(Err(invocation.ended_error())).boxed();
        }
        let me = self.clone();
        let inv = invocation.clone();
        self.inner.session.commit_with(
            move |tx| async move {
                if inv.is_ended() {
                    return Err(inv.ended_error());
                }
                if me.is_closing() {
                    return Err(closed_error(&me.inner.session));
                }
                let found = me.inner.state.lock().live.get(&inv.task_id).cloned();
                let Some(current) = found else {
                    return Err(Error::msg(format!("Task {} is terminal", inv.task_id)));
                };
                if current.state.status() != TaskStatus::Running {
                    return Err(Error::msg(format!(
                        "Task {} is {}",
                        inv.task_id,
                        current.state.status().as_str()
                    )));
                }
                if inv.mode == Mode::Run && current.abort_requested {
                    return Err(Error::msg(format!(
                        "Task {} has a durable abort mark",
                        inv.task_id
                    )));
                }
                change(tx, current).await
            },
            context,
            Some(crate::session::TransactionScope {
                conversation_id: Some(invocation.conversation_id),
                task_id: Some(invocation.task_id),
            }),
        )
    }
}

/// Step decision: continue with the next phase, end the invocation, or end it by writing `faulted`.
enum Decision {
    Continue,
    End,
    Fault(Error),
}

/// Outcome of the phase that just returned, judged by the next step.
#[derive(Clone)]
struct PhaseResult {
    checkpoint: serde_json::Value,
    failure: Option<Error>,
}

/// Replacement definition already reported as unable to take over, per invocation.
enum Reported {
    Unset,
    Missing,
    Task(Task),
}

struct RunState {
    reported: Reported,
}
