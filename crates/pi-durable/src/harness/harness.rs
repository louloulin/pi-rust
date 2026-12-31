//! The Harness: a Session extended with conversation handles, a registry, and the task scheduler. Port of
//! `harness/harness.ts`.
//!
//! Deviations: `view_state`/`task_graph` return the Session's `DocumentState` (the Rust counterpart of Chord's attached
//! replicated state) over JSON values; the scheduler index-size test getter is not ported.

use std::sync::Arc;

use async_trait::async_trait;
use futures::FutureExt;
use parking_lot::Mutex;
use pi_chord::context::{with_abort_signal, without_abort_signal, Context};
use serde_json::json;

use super::agent::{agent_doc, configure, create_agent, resolve_agent, resolve_settings};
use super::compaction::{create_compaction, CompactionInput};
use super::context::read_context;
use super::events::{watch_events, AgentEventStream};
use super::inbox::{inbox_doc, QueueModes};
use super::live::live_doc;
use super::provider::provider_doc;
use super::registry::{builtin_tasks, Registry, RegistrySnapshot};
use super::scheduler::{AbortTaskResult, InvocationBinding, SchedulerOptions, TaskScheduler};
use super::submissions::{AbortResult, Submission, Submissions};
use super::task_graph::TaskGraphView;
use super::types::{
    Agent, AgentChange, AgentState, CompactionReason, ContextView, ConversationAbortOptions,
    ConversationCreateOptions, HarnessInspection, HarnessOptions, SettledTask, SubmissionDraft,
};
use super::usage::{add_usage_state, usage_doc, UsageState};
use super::util::scan_all;
use super::view::ConversationViews;
use crate::entries::RESET_ENTRY_KIND;
use crate::error::{Error, Result};
use crate::ids::{ConversationId, EntryId, SubmissionId, TaskId, ROOT_CONVERSATION_ID};
use crate::session::{CommittedWatch, DocumentState};
use crate::session::{Session, SessionHooks, SessionOptions, Tx};
use crate::types::{
    ConversationOwnership, ConversationQuery, ConversationRecord, Cursor, DraftHead, EntryDraft,
    EntryQuery, EntryRecord, Page, Storage, SubmissionQuery, SubmissionRecord, SubmissionStatus,
    TaskRecord,
};

const SCAN_PAGE_SIZE: usize = 256;

/// What the conveniences apply in the creating commit, after the creation hook.
#[derive(Default)]
struct CreateOptions {
    agent: Option<AgentChange>,
    init: Option<super::types::ConversationInit>,
}

enum CreateTarget {
    Root,
    Independent(ConversationOwnership),
    Fork {
        parent: ConversationId,
        at: EntryId,
        ownership: ConversationOwnership,
    },
}

/// Parts the scheduler and the Session hooks need that are created after them.
struct Late {
    tasks: TaskScheduler,
    submissions: Submissions,
}

#[derive(Default)]
struct LateSlot {
    late: Mutex<Option<Arc<Late>>>,
}

struct HarnessHooks {
    options: HarnessOptions,
    report: Arc<dyn Fn(&Error) + Send + Sync>,
    slot: Arc<LateSlot>,
}

#[async_trait]
impl SessionHooks for HarnessHooks {
    /// The built-in creation hook, in every commit that creates or forks a conversation: empty `pi.live`, `pi.inbox`,
    /// and `pi.usage`, a fresh `pi.provider`, the conversation's `pi.agent` (see [`create_agent`]), then
    /// `HarnessOptions::conversation_created`.
    async fn conversation_created(&self, tx: &Tx, record: &ConversationRecord) -> Result<()> {
        tx.doc(live_doc(), record.id).await?;
        tx.doc(inbox_doc(), record.id).await?;
        tx.doc(usage_doc(), record.id).await?;
        tx.doc(provider_doc(), record.id).await?;
        create_agent(tx, record).await?;
        if let Some(hook) = &self.options.conversation_created {
            hook(tx.clone(), record.clone()).await?;
        }
        Ok(())
    }

    /// Signal and join task invocations after the close listeners and before Storage closes; writes no task outcome.
    async fn before_close(&self) {
        let late = self.slot.late.lock().take();
        if let Some(late) = late {
            late.tasks.join().await;
        }
    }

    fn report(&self, error: &Error) {
        (self.report)(error);
    }
}

struct HarnessInner {
    options: HarnessOptions,
    report: Arc<dyn Fn(&Error) + Send + Sync>,
    session: Session,
    now: Arc<dyn Fn() -> u64 + Send + Sync>,
    tasks: TaskScheduler,
    submissions: Submissions,
    views: ConversationViews,
    task_graph: TaskGraphView,
}

/// Durable agent harness over one Session. Cheap to clone.
#[derive(Clone)]
pub struct Harness {
    inner: Arc<HarnessInner>,
}

/// The host clock, falling back to the system clock never fails in Rust; kept for parity with `safeNow`.
fn host_now(now: Option<Arc<dyn Fn() -> u64 + Send + Sync>>) -> Arc<dyn Fn() -> u64 + Send + Sync> {
    now.unwrap_or_else(|| {
        Arc::new(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0)
        })
    })
}

impl Harness {
    /// Open a Harness over storage. The registry may keep changing while the Harness runs.
    pub async fn open(
        storage: Arc<dyn Storage>,
        options: HarnessOptions,
        context: &Context,
    ) -> Result<Harness> {
        if let Some(signal) = context.abort_signal() {
            if let Some(reason) = signal.reason() {
                return Err(Error::Aborted(pi_pi_chord_abort(reason)));
            }
        }
        let snapshot = options.registry.snapshot();
        let missing: Vec<String> = builtin_tasks()
            .iter()
            .filter(|task| snapshot.task(&task.definition.name).is_none())
            .map(|task| task.definition.name.clone())
            .collect();
        if !missing.is_empty() {
            return Err(Error::msg(format!(
                "Registry lacks built-in tasks {}; create it with Registry::new()",
                missing.join(", ")
            )));
        }
        let harness = Harness::build(storage, options, context);
        if let Err(error) = harness.inner.tasks.open(context).await {
            // The caller's context may be what failed open: close without it, and return the open error.
            let _ = harness.close(&without_abort_signal(context)).await;
            return Err(error);
        }
        Ok(harness)
    }

    fn build(storage: Arc<dyn Storage>, options: HarnessOptions, context: &Context) -> Harness {
        let on_report = options.on_report.clone();
        // `on_report` is the last place an error goes: it cannot fail what called it.
        let report: Arc<dyn Fn(&Error) + Send + Sync> = Arc::new(move |error| {
            if let Some(on_report) = &on_report {
                let on_report = on_report.clone();
                let error = error.clone();
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    on_report(&error)
                }));
            }
        });
        let now = host_now(options.now.clone());
        let slot = Arc::new(LateSlot::default());
        let hooks = Arc::new(HarnessHooks {
            options: options.clone(),
            report: report.clone(),
            slot: slot.clone(),
        });
        let settings_fn = options.settings.clone();
        let retention = settings_fn
            .as_ref()
            .and_then(|settings| settings().document_retention_ms)
            .map(|ms| ms as f64);
        let session = Session::new(
            storage,
            SessionOptions {
                now: Some(now.clone()),
                document_retention_ms: retention,
                hooks: Some(hooks),
            },
        );
        let settings: Arc<dyn Fn() -> super::types::Settings + Send + Sync> = {
            let settings_fn = settings_fn.clone();
            Arc::new(move || {
                resolve_settings(&settings_fn.as_ref().map(|f| f()).unwrap_or_default())
            })
        };
        let late_cell: Arc<Mutex<Option<Arc<Late>>>> = Arc::new(Mutex::new(None));
        let agent_fn: Arc<
            dyn Fn(
                    ConversationId,
                    RegistrySnapshot,
                    Context,
                ) -> futures::future::BoxFuture<'static, Result<Agent>>
                + Send
                + Sync,
        > = {
            let session = session.clone();
            let settings = settings.clone();
            let report = report.clone();
            Arc::new(move |id, snapshot, context| {
                let session = session.clone();
                let settings = settings.clone();
                let report = report.clone();
                async move {
                    resolve_agent_of(&session, id, &snapshot, &settings(), &report, &context).await
                }
                .boxed()
            })
        };
        let env_fn = {
            let session = session.clone();
            let build = options.env.clone();
            Arc::new(move |id: ConversationId, context: Context| {
                let session = session.clone();
                let build = build.clone();
                async move {
                    let Some(build) = build else { return Ok(None) };
                    let cwd = session
                        .snapshot_as::<AgentState>(agent_doc(), id, &context)
                        .await?
                        .and_then(|state| state.cwd);
                    build(
                        super::types::EnvTarget {
                            conversation_id: id,
                            cwd,
                            read: session.clone(),
                        },
                        context,
                    )
                    .await
                }
                .boxed()
            })
        };
        let conversation_fn = {
            let session = session.clone();
            let late_cell = late_cell.clone();
            Arc::new(
                move |id: ConversationId, binding: InvocationBinding, context: Context| {
                    let session = session.clone();
                    let late_cell = late_cell.clone();
                    async move {
                        let ctx = context.clone();
                        let record = session
                            .read_on_line(move |line| {
                                async move { line.storage().conversation(id, &ctx).await }.boxed()
                            })
                            .await?;
                        let Some(late) = late_cell.lock().clone() else {
                            return Ok(None);
                        };
                        Ok(record.map(|_| ConversationHandle {
                            id,
                            binding,
                            submissions: late.submissions.clone(),
                            tasks: late.tasks.clone(),
                        }))
                    }
                    .boxed()
                },
            )
        };
        let report_error = report.clone();
        let tasks = TaskScheduler::new(SchedulerOptions {
            session: session.clone(),
            registry: options.registry.clone(),
            models: options.models.clone(),
            agent: agent_fn,
            settings: settings.clone(),
            env: env_fn,
            now: now.clone(),
            report: Arc::new(move |error| report_error(&error)),
            conversation: conversation_fn,
            context: without_abort_signal(context),
        });
        let queue_settings = settings.clone();
        let resume_tasks = tasks.clone();
        let submissions = Submissions::new(
            session.clone(),
            now.clone(),
            Arc::new(move || {
                let settings = queue_settings();
                QueueModes {
                    steering_mode: settings.steering_mode,
                    follow_up_mode: settings.follow_up_mode,
                }
            }),
            Arc::new(move || resume_tasks.resume()),
        )
        .expect("a new Session is usable");
        let late = Arc::new(Late {
            tasks: tasks.clone(),
            submissions: submissions.clone(),
        });
        *late_cell.lock() = Some(late.clone());
        *slot.late.lock() = Some(late);
        // Break the scheduler cycle through the conversation callback once the Session closes.
        let cell = late_cell.clone();
        let _ = session.subscribe_close(move || {
            cell.lock().take();
        });
        let views = ConversationViews::new(&session).expect("a new Session is usable");
        let task_graph = TaskGraphView::new(&session).expect("a new Session is usable");
        Harness {
            inner: Arc::new(HarnessInner {
                options,
                report,
                session,
                now,
                tasks,
                submissions,
                views,
                task_graph,
            }),
        }
    }

    /// The Session under this Harness.
    pub fn session(&self) -> &Session {
        &self.inner.session
    }

    /// The registry.
    pub fn registry(&self) -> &Registry {
        &self.inner.options.registry
    }

    /// Run one atomic transaction.
    pub async fn commit<T, F, Fut>(&self, change: F, context: &Context) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(Tx) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        self.inner.session.commit(change, context).await
    }

    /// Forward a non-fatal failure to `HarnessOptions::on_report`.
    pub fn report(&self, error: &Error) {
        (self.inner.report)(error);
    }

    /// Enable task scheduling. Idempotent.
    pub fn resume(&self) -> Result<()> {
        self.inner.session.assert_usable()?;
        self.inner.tasks.resume();
        Ok(())
    }

    /// Close the Harness: after the close listeners, task invocations are signalled and joined, then Storage closes.
    pub async fn close(&self, context: &Context) -> Result<()> {
        self.inner.session.close(context).await
    }

    /// Committed task record.
    pub async fn get_task(&self, id: TaskId, context: &Context) -> Result<Option<TaskRecord>> {
        let context = context.clone();
        self.inner
            .session
            .read_on_line(move |line| {
                async move { line.storage().task(id, &context).await }.boxed()
            })
            .await
    }

    /// A disposable read-only state of the task graph; its value is the graph JSON, see
    /// [`TaskGraph`](super::task_graph::TaskGraph).
    pub async fn task_graph(&self, context: &Context) -> Result<DocumentState> {
        self.inner.task_graph.state(context).await
    }

    /// A serialized exact-frame watch of the task graph; cancelling `context` stops it.
    pub async fn watch_task_graph(&self, context: &Context) -> Result<CommittedWatch> {
        self.inner.task_graph.watch(context).await
    }

    /// Point-in-time view of live work.
    pub async fn inspect(&self, context: &Context) -> Result<HarnessInspection> {
        let snapshot = self.inner.options.registry.snapshot();
        let tasks = self.inner.tasks.clone();
        let context = context.clone();
        self.inner
            .session
            .read_on_line(move |line| {
                async move {
                    let (scheduling, task_list) = tasks.inspect(&snapshot).await?;
                    let storage = line.storage();
                    let mut submissions: Vec<SubmissionRecord> = Vec::new();
                    for status in [SubmissionStatus::Queued, SubmissionStatus::Placed] {
                        let query = SubmissionQuery {
                            status: Some(status),
                            ..Default::default()
                        };
                        let found = scan_all(|cursor| {
                            let query = query.clone();
                            let context = context.clone();
                            async move {
                                storage
                                    .scan_submissions(
                                        &query,
                                        SCAN_PAGE_SIZE,
                                        cursor.as_ref(),
                                        &context,
                                    )
                                    .await
                            }
                        })
                        .await?;
                        submissions.extend(found);
                    }
                    submissions.sort_by_key(|record| record.id);
                    Ok(HarnessInspection {
                        scheduling,
                        tasks: task_list,
                        submissions,
                    })
                }
                .boxed()
            })
            .await
    }

    /// A submission handle.
    pub async fn submission(
        &self,
        id: SubmissionId,
        context: &Context,
    ) -> Result<Option<Submission>> {
        self.inner.submissions.get(id, context).await
    }

    /// Withdraw a queued submission.
    pub async fn abort_submission(
        &self,
        id: SubmissionId,
        context: &Context,
        conversation_id: Option<ConversationId>,
    ) -> Result<AbortResult> {
        self.inner
            .submissions
            .abort(id, context, conversation_id)
            .await
    }

    /// Commit an abort mark on a task.
    pub async fn abort_task(&self, id: TaskId, context: &Context) -> Result<AbortTaskResult> {
        self.inner.tasks.abort(id, context, false).await
    }

    /// Wait for a task to be terminal.
    pub async fn wait_for_task(&self, id: TaskId, context: &Context) -> Result<SettledTask> {
        self.inner.tasks.resume();
        self.inner.tasks.wait_for_task(id, context).await
    }

    /// Wait until no live non-background task is left in the Harness.
    pub async fn wait_for_idle(&self, context: &Context) -> Result<()> {
        self.inner.tasks.resume();
        self.inner.tasks.wait_for_idle(None, context).await
    }

    /// Sum every conversation's committed `pi.usage`.
    pub async fn usage(&self, context: &Context) -> Result<UsageState> {
        let session = self.inner.session.clone();
        let ctx = context.clone();
        let conversations = self
            .inner
            .session
            .read_on_line(move |line| {
                async move {
                    let storage = line.storage();
                    scan_all(|cursor| {
                        let ctx = ctx.clone();
                        async move {
                            storage
                                .scan_conversations(
                                    &ConversationQuery::default(),
                                    SCAN_PAGE_SIZE,
                                    cursor.as_ref(),
                                    &ctx,
                                )
                                .await
                        }
                    })
                    .await
                }
                .boxed()
            })
            .await?;
        let mut total = UsageState::default();
        total.models = Default::default();
        total.tools = Default::default();
        for record in conversations {
            if let Some(state) = session
                .snapshot_as::<UsageState>(usage_doc(), record.id, context)
                .await?
            {
                add_usage_state(&mut total, &state);
            }
        }
        Ok(total)
    }

    /// The root conversation, created on first use.
    pub async fn root(
        &self,
        agent: Option<AgentChange>,
        context: &Context,
    ) -> Result<Conversation> {
        self.create(
            CreateTarget::Root,
            CreateOptions { agent, init: None },
            context,
        )
        .await
    }

    /// An existing conversation, or `None`.
    pub async fn conversation(
        &self,
        id: ConversationId,
        context: &Context,
    ) -> Result<Option<Conversation>> {
        self.inner.session.assert_usable()?;
        let ctx = context.clone();
        let record = self
            .inner
            .session
            .read_on_line(move |line| {
                async move { line.storage().conversation(id, &ctx).await }.boxed()
            })
            .await?;
        Ok(record.map(|record| Conversation {
            id: record.id,
            harness: self.clone(),
        }))
    }

    /// Create a conversation owned as `options.ownership` says.
    pub async fn create_conversation(
        &self,
        options: ConversationCreateOptions,
        context: &Context,
    ) -> Result<Conversation> {
        let ConversationCreateOptions {
            ownership,
            agent,
            init,
        } = options;
        self.create(
            CreateTarget::Independent(ownership),
            CreateOptions { agent, init },
            context,
        )
        .await
    }

    async fn create(
        &self,
        target: CreateTarget,
        options: CreateOptions,
        context: &Context,
    ) -> Result<Conversation> {
        self.inner.session.assert_usable()?;
        let id = self
            .inner
            .session
            .commit(
                move |tx| async move {
                    if matches!(target, CreateTarget::Root)
                        && tx.conversation(ROOT_CONVERSATION_ID).await?.is_some()
                    {
                        return Ok(ROOT_CONVERSATION_ID);
                    }
                    let record = match target {
                        CreateTarget::Root => tx.create_root_conversation().await?,
                        CreateTarget::Fork {
                            parent,
                            at,
                            ownership,
                        } => tx.fork_conversation(parent, at, ownership).await?,
                        CreateTarget::Independent(ownership) => {
                            tx.create_conversation(ownership).await?
                        }
                    };
                    if let Some(agent) = &options.agent {
                        configure(&tx, record.id, agent).await?;
                    }
                    if let Some(init) = options.init {
                        init(tx.clone(), record.id).await?;
                    }
                    Ok(record.id)
                },
                context,
            )
            .await?;
        Ok(Conversation {
            id,
            harness: self.clone(),
        })
    }

    /// Resolve a conversation's committed `pi.agent` against the current registry and settings.
    pub async fn resolve_agent(&self, id: ConversationId, context: &Context) -> Result<Agent> {
        let settings = resolve_settings(
            &self
                .inner
                .options
                .settings
                .as_ref()
                .map(|f| f())
                .unwrap_or_default(),
        );
        resolve_agent_of(
            &self.inner.session,
            id,
            &self.inner.options.registry.snapshot(),
            &settings,
            &self.inner.report,
            context,
        )
        .await
    }
}

async fn resolve_agent_of(
    session: &Session,
    id: ConversationId,
    snapshot: &RegistrySnapshot,
    settings: &super::types::Settings,
    report: &Arc<dyn Fn(&Error) + Send + Sync>,
    context: &Context,
) -> Result<Agent> {
    let state = session
        .snapshot_as::<AgentState>(agent_doc(), id, context)
        .await?;
    let report = report.clone();
    Ok(resolve_agent(
        state.as_ref(),
        snapshot,
        settings,
        &move |message| report(&Error::msg(message)),
    ))
}

fn pi_pi_chord_abort(reason: pi_chord::context::AbortReason) -> pi_chord::context::AbortError {
    pi_chord::context::AbortError::new(reason)
}

/// A handle on one conversation.
#[derive(Clone)]
pub struct Conversation {
    /// The conversation's id.
    pub id: ConversationId,
    harness: Harness,
}

impl Conversation {
    /// The conversation's agent resolved against the current registry and settings.
    pub async fn agent(&self, context: &Context) -> Result<Agent> {
        self.harness.resolve_agent(self.id, context).await
    }

    /// Change `pi.agent` in one commit.
    pub async fn configure(&self, change: AgentChange, context: &Context) -> Result<()> {
        let id = self.id;
        self.harness
            .inner
            .session
            .commit(
                move |tx| async move { configure(&tx, id, &change).await },
                context,
            )
            .await
    }

    /// Admit a submission.
    pub async fn submit(
        &self,
        submission: SubmissionDraft,
        context: &Context,
    ) -> Result<Submission> {
        self.harness
            .inner
            .submissions
            .submit(self.id, submission, context)
            .await
    }

    /// Start a manual compaction.
    pub async fn compact(&self, instructions: Option<String>, context: &Context) -> Result<TaskId> {
        self.harness.inner.tasks.resume();
        let id = self.id;
        let input = CompactionInput {
            reason: CompactionReason::Manual,
            instructions,
        };
        self.harness
            .inner
            .session
            .commit(
                move |tx| async move { create_compaction(&tx, id, &input, None).await },
                context,
            )
            .await
    }

    /// A disposable read-only state of this conversation's view mount; its value is the view JSON, see
    /// [`ConversationView`](super::view::ConversationView).
    pub async fn view_state(&self, context: &Context) -> Result<DocumentState> {
        self.harness.inner.views.state(self.id, context).await
    }

    /// A serialized exact-frame watch of this conversation's view mount; cancelling `context` stops it.
    pub async fn watch(&self, context: &Context) -> Result<CommittedWatch> {
        self.harness.inner.views.watch(self.id, context).await
    }

    /// Experimental: attach to this conversation's agent events.
    pub async fn watch_events(&self, context: &Context) -> Result<AgentEventStream> {
        watch_events(&self.harness.inner.views, self.id, context).await
    }

    /// Submit a reset write; `handoff` text becomes the first message of the new context.
    pub async fn reset(&self, handoff: Option<String>, context: &Context) -> Result<()> {
        let mut entry = EntryDraft::new(RESET_ENTRY_KIND);
        entry.head = Some(DraftHead::SelfEntry);
        if let Some(handoff) = handoff {
            entry.model = Some(vec![
                json!({"role": "user", "content": handoff, "timestamp": (self.harness.inner.now)()}),
            ]);
        }
        self.harness
            .inner
            .submissions
            .submit(self.id, SubmissionDraft::write(entry), context)
            .await?;
        Ok(())
    }

    /// Commit `change` with this conversation as the default for `tx.create_task()`.
    pub async fn commit<T, F, Fut>(&self, change: F, context: &Context) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(Tx) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        self.harness
            .inner
            .session
            .commit_with(
                change,
                context,
                Some(crate::session::TransactionScope {
                    conversation_id: Some(self.id),
                    task_id: None,
                }),
            )
            .await
    }

    /// Committed raw active transcript and model context, optionally cut off at `at`.
    pub async fn context(&self, context: &Context, at: Option<EntryId>) -> Result<ContextView> {
        read_context(&self.harness.inner.session, self.id, context, at).await
    }

    /// Scan this conversation's visible entries.
    pub async fn entries(
        &self,
        mut query: EntryQuery,
        limit: usize,
        cursor: Option<Cursor>,
        context: &Context,
    ) -> Result<Page<EntryRecord>> {
        query.conversation_id = self.id;
        let context = context.clone();
        self.harness
            .inner
            .session
            .read_on_line(move |line| {
                async move {
                    line.storage()
                        .scan_entries(&query, limit, cursor.as_ref(), &context)
                        .await
                }
                .boxed()
            })
            .await
    }

    /// Fork at the visible entry `at`.
    pub async fn fork(
        &self,
        at: EntryId,
        options: ConversationCreateOptions,
        context: &Context,
    ) -> Result<Conversation> {
        let ConversationCreateOptions {
            ownership,
            agent,
            init,
        } = options;
        self.harness
            .create(
                CreateTarget::Fork {
                    parent: self.id,
                    at,
                    ownership,
                },
                CreateOptions { agent, init },
                context,
            )
            .await
    }

    /// Abort every live non-background task of the conversation and the conversations it owns; resolves once they are
    /// terminal.
    pub async fn abort(&self, context: &Context, options: ConversationAbortOptions) -> Result<()> {
        self.harness.inner.tasks.resume();
        self.harness
            .inner
            .tasks
            .abort_conversation(self.id, options.background, context)
            .await
    }

    /// Wait until the conversation has no live non-background task.
    pub async fn wait_for_idle(&self, context: &Context) -> Result<()> {
        self.harness.inner.tasks.resume();
        self.harness
            .inner
            .tasks
            .wait_for_idle(Some(self.id), context)
            .await
    }
}

/// Invocation-bound handle for tasks and tools. Every operation, and every operation of a submission it returns,
/// first checks the invocation and runs under its signal, so it rejects once the invocation ends; admitted work stays
/// durable.
#[derive(Clone)]
pub struct ConversationHandle {
    /// The conversation's id.
    pub id: ConversationId,
    binding: InvocationBinding,
    submissions: Submissions,
    tasks: TaskScheduler,
}

impl ConversationHandle {
    fn bind(&self, context: &Context) -> Context {
        with_abort_signal(self.binding.signal.clone(), context)
    }

    /// Admit a submission.
    pub async fn submit(
        &self,
        draft: SubmissionDraft,
        context: &Context,
    ) -> Result<BoundSubmission> {
        (self.binding.check)()?;
        let submission = self
            .submissions
            .submit(self.id, draft, &self.bind(context))
            .await?;
        Ok(BoundSubmission {
            id: submission.id,
            binding: self.binding.clone(),
            submission,
        })
    }

    /// Abort the conversation's tasks.
    pub async fn abort(&self, context: &Context, options: ConversationAbortOptions) -> Result<()> {
        (self.binding.check)()?;
        self.tasks
            .abort_conversation(self.id, options.background, &self.bind(context))
            .await
    }

    /// Wait until the conversation has no live non-background task.
    pub async fn wait_for_idle(&self, context: &Context) -> Result<()> {
        (self.binding.check)()?;
        self.tasks
            .wait_for_idle(Some(self.id), &self.bind(context))
            .await
    }
}

/// A submission whose operations are bound to an invocation.
#[derive(Clone)]
pub struct BoundSubmission {
    /// The submission's id.
    pub id: SubmissionId,
    binding: InvocationBinding,
    submission: Submission,
}

impl BoundSubmission {
    /// The committed record.
    pub async fn status(&self, context: &Context) -> Result<SubmissionRecord> {
        (self.binding.check)()?;
        self.submission
            .status(&with_abort_signal(self.binding.signal.clone(), context))
            .await
    }

    /// Wait for the submission to settle.
    pub async fn wait(&self, context: &Context) -> Result<SubmissionRecord> {
        (self.binding.check)()?;
        self.submission
            .wait(&with_abort_signal(self.binding.signal.clone(), context))
            .await
    }

    /// Withdraw the submission while it is queued.
    pub async fn abort(&self, context: &Context) -> Result<AbortResult> {
        (self.binding.check)()?;
        self.submission
            .abort(&with_abort_signal(self.binding.signal.clone(), context))
            .await
    }
}
