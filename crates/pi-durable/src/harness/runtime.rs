//! Operations of one task invocation. Port of the `TaskRuntime` the scheduler builds (`scheduler.ts`
//! `#runtime`) and of `types.ts` `TaskRuntime`. Every operation rejects after the invocation ends.

use std::sync::Arc;

use futures::future::{BoxFuture, Shared};
use futures::FutureExt;
use parking_lot::Mutex;
use pi_chord::context::{await_with_context, with_abort_signal, AbortSignal, Context};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::agent::agent_hooks;
use super::context::read_context_from;
use super::harness::ConversationHandle;
use super::models::Models;
use super::registry::RegistrySnapshot;
use super::scheduler::{Invocation, InvocationBinding, TaskScheduler};
use super::task::{NextTaskState, Task};
use super::types::{Agent, ContextView, ExecutionEnv, HookHandlers, Settings};
use crate::documents::{DocOwner, DocToken};
use crate::error::{Error, Result};
use crate::ids::{ConversationId, EntryId, TaskId};
use crate::session::{Session, Tx};
use crate::types::{EntryRecord, TaskOutcome, TaskRecord, TaskState, TaskStatus};

type SharedAgent = Shared<BoxFuture<'static, Result<Agent>>>;

/// What a runtime reads for the phase handler it serves: the phase's snapshot and task, and its lazily resolved agent.
pub(crate) struct Phase {
    snapshot: Mutex<RegistrySnapshot>,
    task: Mutex<Task>,
    agent: Mutex<Option<SharedAgent>>,
}

impl Phase {
    pub(crate) fn new(snapshot: RegistrySnapshot, task: Task) -> Self {
        Phase {
            snapshot: Mutex::new(snapshot),
            task: Mutex::new(task),
            agent: Mutex::new(None),
        }
    }

    pub(crate) fn snapshot(&self) -> RegistrySnapshot {
        self.snapshot.lock().clone()
    }

    pub(crate) fn set_snapshot(&self, snapshot: RegistrySnapshot) {
        *self.snapshot.lock() = snapshot;
    }

    pub(crate) fn task(&self) -> Task {
        self.task.lock().clone()
    }

    pub(crate) fn reset_agent(&self) {
        *self.agent.lock() = None;
    }
}

/// Operations of one task invocation. Cheap to clone.
#[derive(Clone)]
pub struct TaskRuntime {
    sched: TaskScheduler,
    invocation: Arc<Invocation>,
    phase: Arc<Phase>,
}

impl TaskRuntime {
    pub(crate) fn new(
        sched: TaskScheduler,
        invocation: Arc<Invocation>,
        phase: Arc<Phase>,
    ) -> Self {
        TaskRuntime {
            sched,
            invocation,
            phase,
        }
    }

    /// The task.
    pub fn task_id(&self) -> TaskId {
        self.invocation.task_id
    }

    /// The task's conversation.
    pub fn conversation_id(&self) -> ConversationId {
        self.invocation.conversation_id
    }

    /// Aborted when the run is signalled by `abort_task()`, the Harness closes, or the invocation ends.
    pub fn signal(&self) -> AbortSignal {
        self.invocation.controller.signal()
    }

    /// The Session, for committed document reads.
    pub fn session(&self) -> &Session {
        &self.sched.inner.session
    }

    /// Registry snapshot of the current phase; refreshed at every phase boundary.
    pub fn registry(&self) -> RegistrySnapshot {
        self.phase.snapshot()
    }

    /// `HarnessOptions::settings`, resolved at each access.
    pub fn settings(&self) -> Settings {
        (self.sched.inner.settings)()
    }

    /// The model layer.
    pub fn models(&self) -> Models {
        self.sched.inner.models.clone()
    }

    /// The Harness clock.
    pub fn now(&self) -> Result<u64> {
        self.invocation.check()?;
        Ok((self.sched.inner.now)())
    }

    /// Forward a non-fatal failure to `HarnessOptions::on_report`.
    pub fn report(&self, error: Error) -> Result<()> {
        self.invocation.check()?;
        (self.sched.inner.report)(error);
        Ok(())
    }

    /// The task's conversation's agent, resolved at most once per phase, at first use, and fixed for the phase.
    pub async fn agent(&self, context: &Context) -> Result<Agent> {
        self.invocation.check()?;
        let shared = {
            let mut slot = self.phase.agent.lock();
            match &*slot {
                Some(shared) => shared.clone(),
                None => {
                    let future = (self.sched.inner.agent)(
                        self.invocation.conversation_id,
                        self.phase.snapshot(),
                        self.invocation.context.clone(),
                    );
                    let shared = future.boxed().shared();
                    *slot = Some(shared.clone());
                    shared
                }
            }
        };
        await_with_context(shared, context)
            .await
            .map_err(Error::Aborted)?
    }

    /// Calls `HarnessOptions::env` for the task's conversation.
    pub async fn env(&self, context: &Context) -> Result<Option<Arc<dyn ExecutionEnv>>> {
        self.invocation.check()?;
        (self.sched.inner.env)(self.invocation.conversation_id, context.clone()).await
    }

    /// Handlers of this task's name from the extensions its conversation selects, in extension order.
    pub async fn hook_handlers(&self, context: &Context) -> Result<Vec<HookHandlers>> {
        let agent = self.agent(context).await?;
        Ok(agent_hooks(&agent, &self.phase.task().definition.name))
    }

    /// A hook failed: once the invocation is signalled the error propagates, otherwise it is reported.
    pub fn hook_failed(&self, error: Error) -> Result<()> {
        if self.invocation.controller.signal().is_aborted() {
            return Err(error);
        }
        (self.sched.inner.report)(error);
        Ok(())
    }

    /// Commit on the Session line after rereading the task. Fails when the task is terminal, the invocation ended,
    /// the Harness is closing, or, in a run invocation, the task carries an abort mark. A returned state replaces the
    /// task's state in the same commit; `None` leaves it unchanged. `tx.create_task()` defaults to the task's
    /// conversation. Inside the callback read only through `tx`.
    pub async fn commit<F, Fut>(&self, change: F, context: &Context) -> Result<()>
    where
        F: FnOnce(Tx, TaskRecord) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<Option<NextTaskState>>> + Send + 'static,
    {
        let sched = self.sched.clone();
        let invocation = self.invocation.clone();
        self.sched
            .gated(
                &self.invocation,
                move |tx, current| async move {
                    let next = change(tx.clone(), current.clone()).await?;
                    if let Some(next) = next {
                        sched.commit_state(&tx, &invocation, &current, next).await?;
                    }
                    Ok(())
                },
                context,
            )
            .await
    }

    /// A gated commit returning a value; the task's state is unchanged.
    pub async fn commit_value<T, F, Fut>(&self, change: F, context: &Context) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(Tx, TaskRecord) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        self.sched.gated(&self.invocation, change, context).await
    }

    /// Read a durable memo of this task.
    pub async fn memo(&self, name: &str, _context: &Context) -> Result<Option<Value>> {
        self.invocation.check()?;
        Ok(self
            .sched
            .live_record_of(self.invocation.task_id)
            .and_then(|record| record.memos.and_then(|memos| memos.get(name).cloned())))
    }

    /// Store `candidate` unless a memo already exists; return the durable winner.
    pub async fn memo_or_set(
        &self,
        name: &str,
        candidate: Value,
        context: &Context,
    ) -> Result<Value> {
        let name = name.to_owned();
        self.sched
            .gated(
                &self.invocation,
                move |tx, current| async move {
                    if let Some(winner) = current.memos.as_ref().and_then(|memos| memos.get(&name))
                    {
                        return Ok(winner.clone());
                    }
                    let mut next = current.clone();
                    let mut memos = next.memos.take().unwrap_or_default();
                    memos.insert(name, candidate.clone());
                    next.memos = Some(memos);
                    tx.set_task(next)?;
                    Ok(candidate)
                },
                context,
            )
            .await
    }

    /// Committed task record.
    pub async fn get_task(&self, id: TaskId, context: &Context) -> Result<Option<TaskRecord>> {
        self.invocation.check()?;
        let context = context.clone();
        self.sched
            .inner
            .session
            .read_on_line(move |line| {
                async move { line.storage().task(id, &context).await }.boxed()
            })
            .await
    }

    /// Resolve with the task's terminal receipt; fails when the invocation ends.
    pub async fn wait_for_task(&self, id: TaskId, context: &Context) -> Result<TaskRecord> {
        self.invocation.check()?;
        let bound = with_abort_signal(self.signal(), context);
        self.sched.wait_for_task(id, &bound).await
    }

    /// Abort a task this task owns, as `Harness::abort_task` does, and resolve once it is terminal. Fails for a task
    /// another owns; resolves at once for a terminal one.
    pub async fn abort_owned(&self, id: TaskId, context: &Context) -> Result<()> {
        self.invocation.check()?;
        let bound = with_abort_signal(self.signal(), context);
        let record = self.get_task(id, &bound).await?;
        if record.as_ref().and_then(|record| record.owner) != Some(self.invocation.task_id) {
            return Err(Error::msg(format!(
                "Task {id} is not owned by task {}",
                self.invocation.task_id
            )));
        }
        if record.is_some_and(|record| record.state.status() == TaskStatus::Terminal) {
            return Ok(());
        }
        self.sched.abort(id, &bound, true).await?;
        self.sched.wait_for_task(id, &bound).await?;
        Ok(())
    }

    /// Live tasks this task owns directly, in ID order. Tasks in conversations it owns are not included.
    pub async fn owned_tasks(&self, context: &Context) -> Result<Vec<TaskRecord>> {
        self.invocation.check()?;
        let sched = self.sched.clone();
        let invocation = self.invocation.clone();
        let context = context.clone();
        self.sched
            .inner
            .session
            .read_on_line(move |_| {
                async move {
                    // The step that ends the invocation may have run on the line before this.
                    invocation.check()?;
                    if let Some(signal) = context.abort_signal() {
                        if let Some(reason) = signal.reason() {
                            return Err(Error::Aborted(pi_chord::context::AbortError::new(reason)));
                        }
                    }
                    Ok(sched.owned_records(invocation.task_id))
                }
                .boxed()
            })
            .await
    }

    /// Outcomes of terminal tasks, in order; fails when one is missing or not terminal. Used after a wait.
    pub async fn outcomes(&self, ids: &[TaskId], context: &Context) -> Result<Vec<TaskOutcome>> {
        self.invocation.check()?;
        let ids = ids.to_vec();
        let context = context.clone();
        self.sched
            .inner
            .session
            .read_on_line(move |line| {
                async move {
                    let mut outcomes = Vec::new();
                    for id in ids {
                        match line
                            .storage()
                            .task(id, &context)
                            .await?
                            .map(|record| record.state)
                        {
                            Some(TaskState::Terminal { outcome }) => outcomes.push(outcome),
                            _ => return Err(Error::msg(format!("Task {id} is not terminal"))),
                        }
                    }
                    Ok(outcomes)
                }
                .boxed()
            })
            .await
    }

    /// Invocation-bound handle of an existing conversation; `None` when absent.
    pub async fn conversation(
        &self,
        id: ConversationId,
        context: &Context,
    ) -> Result<Option<ConversationHandle>> {
        self.invocation.check()?;
        let invocation = self.invocation.clone();
        let binding = InvocationBinding {
            signal: self.signal(),
            check: Arc::new(move || invocation.check()),
        };
        (self.sched.inner.conversation)(id, binding, context.clone()).await
    }

    /// Committed entry visible from the task's conversation.
    pub async fn entry(&self, id: EntryId, context: &Context) -> Result<Option<EntryRecord>> {
        self.invocation.check()?;
        let conversation_id = self.invocation.conversation_id;
        let context = context.clone();
        self.sched
            .inner
            .session
            .read_on_line(move |line| {
                async move {
                    Ok(line
                        .storage()
                        .visible_entry(conversation_id, id, &context)
                        .await?
                        .map(|found| found.entry))
                }
                .boxed()
            })
            .await
    }

    /// An entry of `kind`; `None` when absent, not visible, or of another kind.
    pub async fn entry_of(
        &self,
        kind: &str,
        id: EntryId,
        context: &Context,
    ) -> Result<Option<EntryRecord>> {
        Ok(self
            .entry(id, context)
            .await?
            .filter(|entry| entry.kind == kind))
    }

    /// Committed raw active transcript and model context, optionally cut off at the visible entry `at`.
    pub async fn context(
        &self,
        conversation_id: ConversationId,
        context: &Context,
        at: Option<EntryId>,
    ) -> Result<ContextView> {
        self.invocation.check()?;
        let previous = self.sched.kept_context(conversation_id);
        let (view, range) = read_context_from(
            &self.sched.inner.session,
            conversation_id,
            context,
            at,
            previous.as_ref(),
        )
        .await?;
        if let Some(range) = range {
            self.sched
                .keep_context(conversation_id, range, &self.invocation);
        }
        Ok(view)
    }

    /// Resolve once the Harness clock reaches `until`; fails when the invocation or `context` is cancelled.
    pub async fn sleep(&self, until: u64, context: &Context) -> Result<()> {
        self.invocation.check()?;
        let mut signals = vec![self.signal()];
        if let Some(signal) = context.abort_signal() {
            signals.push(signal.clone());
        }
        let signal = AbortSignal::any(signals);
        loop {
            if let Some(reason) = signal.reason() {
                return Err(Error::Aborted(pi_chord::context::AbortError::new(reason)));
            }
            let now = (self.sched.inner.now)();
            if until <= now {
                return Ok(());
            }
            let wait = std::time::Duration::from_millis((until - now).min(2_147_483_647));
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = signal.wait() => {}
            }
        }
    }

    /// The committed value of a singleton document.
    pub async fn snapshot(
        &self,
        token: &DocToken,
        owner: impl Into<DocOwner>,
        context: &Context,
    ) -> Result<Option<Arc<Value>>> {
        self.invocation.check()?;
        self.sched
            .inner
            .session
            .snapshot(token, owner, context)
            .await
    }

    /// [`TaskRuntime::snapshot`] deserialized.
    pub async fn snapshot_as<T: DeserializeOwned>(
        &self,
        token: &DocToken,
        owner: impl Into<DocOwner>,
        context: &Context,
    ) -> Result<Option<T>> {
        self.invocation.check()?;
        self.sched
            .inner
            .session
            .snapshot_as(token, owner, context)
            .await
    }

    /// The committed value of one family member.
    pub async fn snapshot_family(
        &self,
        token: &DocToken,
        owner: impl Into<DocOwner>,
        key: &str,
        context: &Context,
    ) -> Result<Option<Arc<Value>>> {
        self.invocation.check()?;
        self.sched
            .inner
            .session
            .snapshot_family(token, owner, key, context)
            .await
    }
}
