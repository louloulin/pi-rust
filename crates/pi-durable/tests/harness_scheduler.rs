//! Port of `test/harness-scheduler-indexes.test.ts` and `test/harness-scheduler-retention.test.ts`.
//!
//! Skipped (reason): the Rust scheduler resolves ownership by walking up from a task (H3) and has no
//! `SCHEDULER_INDEX_SIZES` getter, so every assertion on index sizes (`live`, `settled`, `below`, `unloaded`,
//! `dropQueue`, "forgets ended subagent chains", "keeps no more after all work ended than a fresh reopen", "drops what
//! a read loaded after reopen" and the size half of "drops what a rejected commit's chain load read") is not ported.
//! Their behavioral halves are kept: what the scheduler holds, aborts, withdraws or finalizes. Also skipped: "does not
//! scan queued submissions for an input when nothing cancels" (counts `scanSubmissions` calls of an index
//! optimization the walk-up resolver does not have), "keeps a scope busy while the chain of new work below a forgotten
//! conversation loads" (the Rust scheduler never forgets settled tasks or conversation edges, so a held second read of
//! the conversation record does not exist; the not-yet-loaded case after a reopen is the kept test below) and the 20,000-deep chain (covered at depth 400 by
//! `harness_ownership`). Every `openNodeSqliteStorage` reopen uses `MemoryStorage::reopen`.
#![allow(dead_code)]

mod harness_boundary_support;
mod harness_support;
mod support;

use std::sync::Arc;

use async_trait::async_trait;
use harness_boundary_support::*;
use harness_support::{install, open, setup, wait_for, Setup};
use parking_lot::Mutex;
use pi_durable::harness::live::{update_live, RunState};
use pi_durable::harness::NextTaskState;
use pi_durable::harness::{
    define_task, Conversation, Extension, Harness, SubmissionDraft, Task, TaskRuntime,
};
use pi_durable::ids::{ConversationId, TaskId};
use pi_durable::session::{create_session, SessionOptions};
use pi_durable::types::{
    ConversationOwnership, JoinPolicy, StorageWrite, SubmissionStatus, TaskAbortReason,
    TaskOptions, TaskOutcome, TaskOutcomeError, TaskOwnership, TaskRecord, TaskState, TaskStatus,
};
use pi_durable::Error;
use serde_json::{json, Value};
use support::ControlledStorage;

use harness_support::ctx;

#[derive(Clone)]
struct Fx {
    gates: Gates<()>,
    runs: Counts,
    owned: Arc<Mutex<std::collections::HashMap<String, Vec<TaskId>>>>,
    runtimes: Arc<Mutex<std::collections::HashMap<String, TaskRuntime>>>,
    rejections: Arc<Mutex<Vec<String>>>,
    /// The conversation the spawner and rejected tasks work in, set once its ID is known.
    into: Arc<Mutex<Option<ConversationId>>>,
}

impl Fx {
    fn new() -> Fx {
        Fx {
            gates: Gates::new(),
            runs: Counts::new(),
            owned: Arc::default(),
            runtimes: Arc::default(),
            rejections: Arc::default(),
            into: Arc::default(),
        }
    }

    fn open(&self, name: &str) {
        self.gates.open(name, ());
    }
}

fn name_of(task: &TaskRecord) -> String {
    task.input["name"].as_str().expect("task name").to_owned()
}

fn abort_ends_aborted() -> impl Fn(
    TaskRecord,
    TaskRuntime,
    pi_chord::context::Context,
) -> futures::future::BoxFuture<'static, pi_durable::Result<()>>
       + Send
       + Sync
       + 'static {
    |_task, runtime, context| {
        Box::pin(async move {
            runtime
                .commit(|_, _| async { Ok(Some(aborted_next(None))) }, &context)
                .await
        })
    }
}

/// Holds until its gate opens, then completes; its abort handler ends it `aborted`.
fn hold_task(fx: &Fx) -> Task {
    let (run_fx, abort_fx) = (fx.clone(), fx.clone());
    define_task(
        "test.index.hold",
        1,
        |_| Ok(json!({"phase": "hold"})),
        move |task, runtime, context| {
            let fx = abort_fx.clone();
            async move {
                if task.input["slowAbort"] == json!(true) {
                    let gate = format!("abort.{}", name_of(&task));
                    let signal = runtime.signal();
                    tokio::select! {
                        _ = fx.gates.wait(&gate) => {}
                        _ = signal.wait() => return Err(Error::msg("signalled")),
                    }
                }
                runtime
                    .commit(|_, _| async { Ok(Some(aborted_next(None))) }, &context)
                    .await
            }
        },
    )
    .phase("hold", move |task, runtime, context| {
        let fx = run_fx.clone();
        async move {
            let name = name_of(&task);
            fx.runs.bump(&name);
            let signal = runtime.signal();
            tokio::select! {
                _ = fx.gates.wait(&name) => {}
                _ = signal.wait() => return Err(Error::msg("aborted")),
            }
            runtime
                .commit(
                    |_, _| async { Ok(Some(completed_next(Value::Null))) },
                    &context,
                )
                .await
        }
    })
    .build()
}

/// Records its owned tasks once its `look.<name>` gate opens, then holds until its own gate opens.
fn probe_task(fx: &Fx) -> Task {
    let run_fx = fx.clone();
    define_task(
        "test.index.probe",
        1,
        |_| Ok(json!({"phase": "look"})),
        abort_ends_aborted(),
    )
    .phase("look", move |task, runtime, context| {
        let fx = run_fx.clone();
        async move {
            let name = name_of(&task);
            fx.runtimes.lock().insert(name.clone(), runtime.clone());
            let signal = runtime.signal();
            let look = format!("look.{name}");
            tokio::select! {
                _ = fx.gates.wait(&look) => {}
                _ = signal.wait() => return Err(Error::msg("aborted")),
            }
            let ids = runtime
                .owned_tasks(&context)
                .await?
                .into_iter()
                .map(|record| record.id)
                .collect();
            fx.owned.lock().insert(name.clone(), ids);
            tokio::select! {
                _ = fx.gates.wait(&name) => {}
                _ = signal.wait() => return Err(Error::msg("aborted")),
            }
            runtime
                .commit(
                    |_, _| async { Ok(Some(completed_next(Value::Null))) },
                    &context,
                )
                .await
        }
    })
    .build()
}

/// Holds until its gate opens, then creates a held task `inside.<name>` in conversation `input.into` and ends.
fn spawner_task(fx: &Fx, hold: Task) -> Task {
    let run_fx = fx.clone();
    define_task(
        "test.retention.spawner",
        1,
        |_| Ok(json!({"phase": "hold"})),
        abort_ends_aborted(),
    )
    .phase("hold", move |task, runtime, context| {
        let fx = run_fx.clone();
        let hold = hold.clone();
        async move {
            let name = name_of(&task);
            let signal = runtime.signal();
            tokio::select! {
                _ = fx.gates.wait(&name) => {}
                _ = signal.wait() => return Err(Error::msg("aborted")),
            }
            let into = fx.into.lock().expect("target conversation set");
            runtime
                .commit(
                    move |tx, _| async move {
                        let mut options = TaskOptions::new(TaskOwnership::Conversation);
                        options.conversation_id = Some(into);
                        tx.create_task(&hold, json!({"name": format!("inside.{name}")}), options)
                            .await?;
                        Ok(Some(completed_next(Value::Null)))
                    },
                    &context,
                )
                .await
        }
    })
    .build()
}

/// Holds until `rejected` opens, then tries one terminal commit that creates a task in conversation `into` and a child
/// of its own, which the Transaction rejects as the task is ending. Catches the rejection and holds.
fn rejected_task(fx: &Fx, hold: Task) -> Task {
    let run_fx = fx.clone();
    define_task(
        "test.retention.rejected",
        1,
        |_| Ok(json!({"phase": "hold"})),
        abort_ends_aborted(),
    )
    .phase("hold", move |task, runtime, context| {
        let fx = run_fx.clone();
        let hold = hold.clone();
        async move {
            let signal = runtime.signal();
            tokio::select! {
                _ = fx.gates.wait("rejected") => {}
                _ = signal.wait() => return Err(Error::msg("aborted")),
            }
            let into = fx.into.lock().expect("target conversation set");
            let id = task.id;
            let result = runtime
                .commit(
                    move |tx, _| async move {
                        let mut options = TaskOptions::new(TaskOwnership::Conversation);
                        options.conversation_id = Some(into);
                        tx.create_task(&hold, json!({"name": "staged"}), options)
                            .await?;
                        tx.create_task(
                            &hold,
                            json!({"name": "child"}),
                            TaskOptions::new(TaskOwnership::Task(id)),
                        )
                        .await?;
                        Ok(Some(completed_next(Value::Null)))
                    },
                    &context,
                )
                .await;
            if let Err(error) = result {
                fx.rejections.lock().push(error.to_string());
            }
            signal.wait().await;
            Err(Error::msg("aborted"))
        }
    })
    .build()
}

/// Waits on the tasks in its input, then completes.
fn waiter_task() -> Task {
    define_task(
        "test.retention.waiter",
        1,
        |_| Ok(json!({"phase": "wait"})),
        abort_ends_aborted(),
    )
    .phase("wait", |task, runtime, context| async move {
        let on: Vec<TaskId> = serde_json::from_value(task.input["on"].clone())?;
        runtime
            .commit(
                move |_, _| async move {
                    Ok(Some(NextTaskState::waiting(
                        &json!({"phase": "done"}),
                        on,
                        JoinPolicy::AllSettled,
                    )?))
                },
                &context,
            )
            .await
    })
    .phase("done", |_task, runtime, context| async move {
        runtime
            .commit(
                |_, _| async { Ok(Some(completed_next(Value::Null))) },
                &context,
            )
            .await
    })
    .build()
}

#[derive(Clone)]
struct Tasks {
    hold: Task,
    probe: Task,
    spawner: Task,
    rejected: Task,
    waiter: Task,
}

struct Env {
    fx: Fx,
    setup: Setup,
    tasks: Tasks,
    harness: Harness,
    root: Conversation,
}

fn tasks_for(fx: &Fx) -> Tasks {
    let hold = hold_task(fx);
    Tasks {
        hold: hold.clone(),
        probe: probe_task(fx),
        spawner: spawner_task(fx, hold.clone()),
        rejected: rejected_task(fx, hold),
        waiter: waiter_task(),
    }
}

fn install_tasks(setup: &Setup, tasks: &Tasks) {
    install(
        &setup.registry,
        Extension::new("tasks")
            .with_task(tasks.hold.clone())
            .with_task(tasks.probe.clone())
            .with_task(tasks.spawner.clone())
            .with_task(tasks.rejected.clone())
            .with_task(tasks.waiter.clone()),
    );
}

impl Env {
    async fn new() -> Env {
        Env::on(support_memory()).await
    }

    async fn on(storage: Arc<dyn pi_durable::types::Storage>) -> Env {
        let fx = Fx::new();
        let setup = setup();
        let tasks = tasks_for(&fx);
        install_tasks(&setup, &tasks);
        let harness = open(storage, &setup).await;
        let root = harness.root(None, ctx()).await.unwrap();
        harness.resume().unwrap();
        Env {
            fx,
            setup,
            tasks,
            harness,
            root,
        }
    }

    /// Reopen over `storage` with the same registry; the gates are fresh.
    async fn reopened(self, storage: Arc<dyn pi_durable::types::Storage>) -> Env {
        let fx = Fx::new();
        let tasks = tasks_for(&fx);
        let setup = setup();
        install_tasks(&setup, &tasks);
        let harness = open(storage, &setup).await;
        Env {
            fx,
            setup,
            tasks,
            harness,
            root: self.root.clone(),
        }
    }

    async fn close(&self) {
        self.harness.close(ctx()).await.unwrap();
    }
}

fn support_memory() -> Arc<dyn pi_durable::types::Storage> {
    harness_support::memory()
}

fn task_options(ownership: TaskOwnership) -> TaskOptions {
    TaskOptions::new(ownership)
}

async fn create(
    conversation: &Conversation,
    task: &Task,
    input: Value,
    options: TaskOptions,
) -> TaskId {
    let task = task.clone();
    conversation
        .commit(
            move |tx| async move { tx.create_task(&task, input, options).await },
            ctx(),
        )
        .await
        .unwrap()
}

async fn record(harness: &Harness, id: TaskId) -> TaskRecord {
    harness
        .get_task(id, ctx())
        .await
        .unwrap()
        .expect("task exists")
}

async fn wait_status(harness: &Harness, id: TaskId, expected: TaskStatus) {
    let harness = harness.clone();
    wait_for(|| {
        let harness = harness.clone();
        async move { record(&harness, id).await.state.status() == expected }
    })
    .await;
}

async fn finished(harness: &Harness, id: TaskId) -> &'static str {
    outcome_status(&harness.wait_for_task(id, ctx()).await.unwrap())
}

/// Mark `conversation` busy with `task` standing in for its run, so submissions queue.
async fn busy(conversation: &Conversation, task: TaskId) {
    let id = conversation.id;
    conversation
        .commit(
            move |tx| async move {
                update_live(&tx, id, |live| {
                    live.run = Some(RunState {
                        task_id: task,
                        inputs: Vec::new(),
                    })
                })
                .await?;
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
}

fn with_state(record: &TaskRecord, state: TaskState) -> TaskRecord {
    let mut next = record.clone();
    next.state = state;
    next
}

fn under(owner: TaskId) -> TaskOptions {
    task_options(TaskOwnership::Task(owner))
}

fn in_conversation() -> TaskOptions {
    task_options(TaskOwnership::Conversation)
}

fn in_conversation_of(id: ConversationId) -> TaskOptions {
    let mut options = in_conversation();
    options.conversation_id = Some(id);
    options
}

// ---------------------------------------------------------------------------------------------------------------
// harness-scheduler-indexes

/// Records, per leaf write, the abort reason of every commit that abort-marks `target`.
struct RecordMarks {
    target: Mutex<Option<TaskId>>,
    reasons: Mutex<Vec<Option<TaskAbortReason>>>,
}

#[async_trait]
impl Hooks for RecordMarks {
    async fn commit(&self, writes: &[StorageWrite]) -> pi_durable::Result<()> {
        let target = *self.target.lock();
        for write in writes {
            if let StorageWrite::Task { value } = write {
                if Some(value.id) == target && value.abort_requested {
                    self.reasons.lock().push(value.abort_reason);
                }
            }
        }
        Ok(())
    }
}

#[tokio::test]
async fn takes_a_cascades_reason_from_the_nearest_cancelling_owner() {
    // top (abort requested) -> middle (restart-marked) -> leaf: the leaf gets middle's `restart` first, as the nearest
    // cancelling owner, and the request only once middle carries it.
    let inner = ControlledStorage::new();
    let fx = Fx::new();
    let hold = hold_task(&fx);
    let session = create_session(inner.clone(), SessionOptions::default());
    let ids = {
        let hold = hold.clone();
        session
            .commit(
                move |tx| async move {
                    let conversation = tx
                        .create_conversation(ConversationOwnership::Ownerless)
                        .await?;
                    let top = tx
                        .create_task(
                            &hold,
                            json!({"name": "top"}),
                            in_conversation_of(conversation.id),
                        )
                        .await?;
                    let middle = tx
                        .create_task(&hold, json!({"name": "middle"}), under(top))
                        .await?;
                    let leaf = tx
                        .create_task(&hold, json!({"name": "leaf"}), under(middle))
                        .await?;
                    Ok((top, middle, leaf))
                },
                ctx(),
            )
            .await
            .unwrap()
    };
    let (top, middle, leaf) = ids;
    session
        .commit(
            move |tx| async move {
                let top_record = tx.task(top).await?.expect("top");
                let middle_record = tx.task(middle).await?.expect("middle");
                tx.set_task(with_abort(top_record, true, None))?;
                tx.set_task(with_abort(
                    middle_record,
                    true,
                    Some(TaskAbortReason::Restart),
                ))
            },
            ctx(),
        )
        .await
        .unwrap();
    session.close(ctx()).await.unwrap();
    inner.reopen();
    let hooks = Arc::new(RecordMarks {
        target: Mutex::new(Some(leaf)),
        reasons: Mutex::new(Vec::new()),
    });
    let storage = HookStorage::over(inner, hooks.clone());
    let setup = setup();
    install(&setup.registry, Extension::new("tasks").with_task(hold));
    let harness = open(storage, &setup).await;
    harness.resume().unwrap();
    for id in [leaf, middle, top] {
        harness.wait_for_task(id, ctx()).await.unwrap();
    }
    assert_eq!(
        hooks.reasons.lock().first().copied(),
        Some(Some(TaskAbortReason::Restart))
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn finalizes_a_chain_of_held_owners_in_the_commit_that_frees_the_last_one() {
    let storage = ControlledStorage::new();
    let env = Env::on(storage.clone()).await;
    let hold = env.tasks.hold.clone();
    let (top, middle, leaf) = env
        .root
        .commit(
            move |tx| async move {
                let top = tx
                    .create_task(&hold, json!({"name": "top"}), in_conversation())
                    .await?;
                let middle = tx
                    .create_task(&hold, json!({"name": "middle"}), under(top))
                    .await?;
                let leaf = tx
                    .create_task(&hold, json!({"name": "leaf"}), under(middle))
                    .await?;
                Ok((top, middle, leaf))
            },
            ctx(),
        )
        .await
        .unwrap();
    env.fx.open("top");
    env.fx.open("middle");
    wait_status(&env.harness, top, TaskStatus::Completing).await;
    wait_status(&env.harness, middle, TaskStatus::Completing).await;
    env.fx.open("leaf");
    assert_eq!(finished(&env.harness, top).await, "completed");
    // The commit, by index, that wrote each terminal record.
    let mut ended_in = std::collections::HashMap::new();
    for (index, writes) in storage.commits.lock().iter().enumerate() {
        for write in writes {
            if let StorageWrite::Task { value } = write {
                if value.state.status() == TaskStatus::Terminal {
                    ended_in.insert(value.id, index);
                }
            }
        }
    }
    // Both owners end in one finalize commit, after the leaf's.
    assert_eq!(ended_in[&middle], ended_in[&top]);
    assert!(ended_in[&middle] > ended_in[&leaf]);
    env.close().await;
}

/// Holds the read of one conversation record while `armed`.
struct HoldConversation {
    target: Mutex<Option<ConversationId>>,
    held: Arc<tokio::sync::watch::Sender<bool>>,
    reads: std::sync::atomic::AtomicUsize,
    reached: Arc<tokio::sync::Notify>,
    /// Hold only the nth read of the target (1-based); `0` holds every read.
    nth: std::sync::atomic::AtomicUsize,
}

impl HoldConversation {
    fn new() -> Arc<HoldConversation> {
        Arc::new(HoldConversation {
            target: Mutex::new(None),
            held: Arc::new(tokio::sync::watch::channel(true).0),
            reads: std::sync::atomic::AtomicUsize::new(0),
            reached: Arc::new(tokio::sync::Notify::new()),
            nth: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    fn release(&self) {
        self.held.send_replace(false);
    }
}

#[async_trait]
impl Hooks for HoldConversation {
    async fn conversation(&self, id: ConversationId) -> pi_durable::Result<()> {
        if *self.target.lock() != Some(id) {
            return Ok(());
        }
        let nth = self.nth.load(std::sync::atomic::Ordering::SeqCst);
        let read = self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if nth != 0 && read != nth {
            return Ok(());
        }
        self.reached.notify_one();
        let mut receiver = self.held.subscribe();
        let _ = receiver.wait_for(|held| !*held).await;
        Ok(())
    }
}

#[tokio::test]
async fn keeps_a_scope_busy_after_reopen_for_work_below_an_ended_task_whose_chain_is_not_loaded_yet(
) {
    let inner = ControlledStorage::new();
    let env = Env::on(inner.clone()).await;
    // root conversation -> owner (ends) -> conversation C -> inner (created after owner ended).
    let hold = env.tasks.hold.clone();
    let (owner, child) = env
        .root
        .commit(
            move |tx| async move {
                let owner = tx
                    .create_task(&hold, json!({"name": "owner"}), in_conversation())
                    .await?;
                let child = tx
                    .create_conversation(ConversationOwnership::Task(owner))
                    .await?;
                Ok((owner, child.id))
            },
            ctx(),
        )
        .await
        .unwrap();
    env.fx.open("owner");
    env.harness.wait_for_task(owner, ctx()).await.unwrap();
    let conversation = env
        .harness
        .conversation(child, ctx())
        .await
        .unwrap()
        .unwrap();
    let inner_task = create(
        &conversation,
        &env.tasks.hold,
        json!({"name": "inner"}),
        in_conversation(),
    )
    .await;
    env.close().await;

    // Hold the read of C's record, so the chain above `inner` stays unloaded while idle is decided.
    inner.reopen();
    let hooks = HoldConversation::new();
    *hooks.target.lock() = Some(child);
    let storage = HookStorage::over(inner, hooks.clone());
    let fx = Fx::new();
    let tasks = tasks_for(&fx);
    let setup = setup();
    install_tasks(&setup, &tasks);
    let opening = {
        let setup_registry = setup.registry.clone();
        let _ = setup_registry;
        let storage = storage.clone();
        let faux = setup.faux.clone();
        let registry = setup.registry.clone();
        spawn(async move {
            let options = pi_durable::harness::HarnessOptions::new(faux, registry);
            pi_durable::harness::Harness::open(storage, options, ctx()).await
        })
    };
    // A task whose chain is not loaded counts as inside every scope: the Harness is not idle while the read is held.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    hooks.release();
    let harness = join(opening).await.expect("open harness");
    let root = harness.root(None, ctx()).await.unwrap();
    harness.resume().unwrap();
    fx.open("inner");
    harness.wait_for_task(inner_task, ctx()).await.unwrap();
    root.wait_for_idle(ctx()).await.unwrap();
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn lists_the_live_tasks_a_task_owns_directly_in_id_order_also_after_a_reopen() {
    let storage = ControlledStorage::new();
    let env = Env::on(storage.clone()).await;
    let t = env.tasks.clone();
    // The probe owns: two held tasks, one that ends, a grandchild below the first, and a conversation with a task.
    let (probe, first, ends, second) = env
        .root
        .commit(
            move |tx| async move {
                let probe = tx
                    .create_task(&t.probe, json!({"name": "probe"}), in_conversation())
                    .await?;
                let first = tx
                    .create_task(&t.hold, json!({"name": "first"}), under(probe))
                    .await?;
                let ends = tx
                    .create_task(&t.hold, json!({"name": "ends"}), under(probe))
                    .await?;
                let second = tx
                    .create_task(&t.hold, json!({"name": "second"}), under(probe))
                    .await?;
                tx.create_task(&t.hold, json!({"name": "grandchild"}), under(first))
                    .await?;
                let child = tx
                    .create_conversation(ConversationOwnership::Task(probe))
                    .await?;
                tx.create_task(
                    &t.hold,
                    json!({"name": "inside"}),
                    in_conversation_of(child.id),
                )
                .await?;
                Ok((probe, first, ends, second))
            },
            ctx(),
        )
        .await
        .unwrap();
    let _ = probe;
    env.fx.open("ends");
    env.harness.wait_for_task(ends, ctx()).await.unwrap();
    // The first ends too, but holds its outcome as `completing` while its grandchild runs: still live, so listed.
    env.fx.open("first");
    wait_status(&env.harness, first, TaskStatus::Completing).await;
    env.fx.open("look.probe");
    {
        let fx = env.fx.clone();
        wait_for(|| {
            let fx = fx.clone();
            async move { fx.owned.lock().contains_key("probe") }
        })
        .await;
    }
    assert_eq!(env.fx.owned.lock()["probe"], vec![first, second]);
    env.close().await;

    // After a reopen the rerun sees the same tasks, which an earlier invocation created.
    storage.reopen();
    let env = env.reopened(storage.clone()).await;
    env.harness.resume().unwrap();
    env.fx.open("look.probe");
    {
        let fx = env.fx.clone();
        wait_for(|| {
            let fx = fx.clone();
            async move { fx.owned.lock().contains_key("probe") }
        })
        .await;
    }
    assert_eq!(env.fx.owned.lock()["probe"], vec![first, second]);
    env.close().await;
}

#[tokio::test]
async fn owned_tasks_rejects_once_its_invocation_has_ended() {
    let env = Env::new().await;
    let probe = create(
        &env.root,
        &env.tasks.probe,
        json!({"name": "probe"}),
        in_conversation(),
    )
    .await;
    {
        let fx = env.fx.clone();
        wait_for(|| {
            let fx = fx.clone();
            async move { fx.runtimes.lock().contains_key("probe") }
        })
        .await;
    }
    let runtime = env.fx.runtimes.lock()["probe"].clone();
    // Aborting joins the run invocation, which has ended by then.
    env.harness.abort_task(probe, ctx()).await.unwrap();
    expect_contains(runtime.owned_tasks(ctx()).await, "invocation has ended");
    env.close().await;
}

// ---------------------------------------------------------------------------------------------------------------
// harness-scheduler-retention

/// Live P -> ended B -> ended A -> conversation C, empty. Returns (p, b, a, c).
async fn forgotten_chain(
    env: &Env,
    p_task: &Task,
    p_input: Value,
) -> (TaskId, TaskId, TaskId, ConversationId) {
    let (hold, p_task) = (env.tasks.hold.clone(), p_task.clone());
    env.root
        .commit(
            move |tx| async move {
                let p = tx.create_task(&p_task, p_input, in_conversation()).await?;
                let b = tx
                    .create_task(&hold, json!({"name": "b"}), under(p))
                    .await?;
                let a = tx
                    .create_task(&hold, json!({"name": "a"}), under(b))
                    .await?;
                let c = tx
                    .create_conversation(ConversationOwnership::Task(a))
                    .await?;
                Ok((p, b, a, c.id))
            },
            ctx(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn holds_a_live_owner_for_work_later_created_in_a_forgotten_conversation_loading_its_chain_again(
) {
    let env = Env::new().await;
    let (p, b, _a, c) = forgotten_chain(&env, &env.tasks.hold.clone(), json!({"name": "p"})).await;
    env.fx.open("a");
    env.fx.open("b");
    env.harness.wait_for_task(b, ctx()).await.unwrap();
    let conversation = env.harness.conversation(c, ctx()).await.unwrap().unwrap();
    let d = create(
        &conversation,
        &env.tasks.hold,
        json!({"name": "d"}),
        in_conversation(),
    )
    .await;
    env.fx.open("p");
    wait_status(&env.harness, p, TaskStatus::Completing).await;
    env.fx.open("d");
    assert_eq!(finished(&env.harness, d).await, "completed");
    assert_eq!(finished(&env.harness, p).await, "completed");
    env.close().await;
}

#[tokio::test]
async fn holds_an_owner_for_work_its_own_terminal_commit_creates_below_a_forgotten_chain() {
    let env = Env::new().await;
    // Live P (a spawner) -> ended B -> ended A -> conversation C, empty. P's terminal commit creates D in C.
    let (hold, spawner) = (env.tasks.hold.clone(), env.tasks.spawner.clone());
    // The spawner needs C's ID in its input: create C under a placeholder owner first, then point the spawner at it.
    let (p, b, c) = env
        .root
        .commit(
            move |tx| async move {
                let p = tx
                    .create_task(&spawner, json!({"name": "p", "into": 0}), in_conversation())
                    .await?;
                let b = tx
                    .create_task(&hold, json!({"name": "b"}), under(p))
                    .await?;
                let a = tx
                    .create_task(&hold, json!({"name": "a"}), under(b))
                    .await?;
                let c = tx
                    .create_conversation(ConversationOwnership::Task(a))
                    .await?;
                Ok((p, b, c.id))
            },
            ctx(),
        )
        .await
        .unwrap();
    *env.fx.into.lock() = Some(c);
    env.fx.open("a");
    env.fx.open("b");
    env.harness.wait_for_task(b, ctx()).await.unwrap();
    env.fx.open("p");
    wait_status(&env.harness, p, TaskStatus::Completing).await;
    env.fx.open("inside.p");
    assert_eq!(finished(&env.harness, p).await, "completed");
    env.close().await;
}

#[tokio::test]
async fn withdraws_an_input_queued_in_a_forgotten_conversation_below_an_abort_marked_owner() {
    let env = Env::new().await;
    // Live P -> ended B -> conversation C with no task; C gets a queued input while P is cancelling.
    let t = env.tasks.clone();
    let (p, b, c, keep) = env
        .root
        .commit(
            move |tx| async move {
                let p = tx
                    .create_task(&t.hold, json!({"name": "p"}), in_conversation())
                    .await?;
                let b = tx
                    .create_task(&t.hold, json!({"name": "b"}), under(p))
                    .await?;
                let c = tx
                    .create_conversation(ConversationOwnership::Task(b))
                    .await?;
                // A live child keeps P holding its abort until the input is withdrawn and the child ends.
                let keep = tx
                    .create_task(&t.hold, json!({"name": "keep"}), under(p))
                    .await?;
                Ok((p, b, c.id, keep))
            },
            ctx(),
        )
        .await
        .unwrap();
    env.fx.open("b");
    env.harness.wait_for_task(b, ctx()).await.unwrap();
    let conversation = env.harness.conversation(c, ctx()).await.unwrap().unwrap();
    // Busy, so the input queues instead of starting a run.
    busy(&conversation, keep).await;
    let queued = conversation
        .submit(SubmissionDraft::input("later"), ctx())
        .await
        .unwrap()
        .id;
    env.harness.abort_task(p, ctx()).await.unwrap();
    let harness = env.harness.clone();
    wait_for(|| {
        let harness = harness.clone();
        async move {
            harness
                .submission(queued, ctx())
                .await
                .unwrap()
                .unwrap()
                .status(ctx())
                .await
                .unwrap()
                .status
                == SubmissionStatus::Unanswered
        }
    })
    .await;
    let settled = harness
        .submission(queued, ctx())
        .await
        .unwrap()
        .unwrap()
        .status(ctx())
        .await
        .unwrap();
    assert_eq!(settled.reason.as_deref(), Some("aborted"));
    env.harness.wait_for_task(p, ctx()).await.unwrap();
    env.close().await;
}

#[tokio::test]
async fn aborts_work_created_in_a_forgotten_conversation_below_an_abort_marked_owner_before_it_runs(
) {
    let env = Env::new().await;
    let t = env.tasks.clone();
    let (p, b, c, keep) = env
        .root
        .commit(
            move |tx| async move {
                let p = tx
                    .create_task(&t.hold, json!({"name": "p"}), in_conversation())
                    .await?;
                let b = tx
                    .create_task(&t.hold, json!({"name": "b"}), under(p))
                    .await?;
                let c = tx
                    .create_conversation(ConversationOwnership::Task(b))
                    .await?;
                let keep = tx
                    .create_task(
                        &t.hold,
                        json!({"name": "keep", "slowAbort": true}),
                        under(p),
                    )
                    .await?;
                Ok((p, b, c.id, keep))
            },
            ctx(),
        )
        .await
        .unwrap();
    env.fx.open("b");
    env.harness.wait_for_task(b, ctx()).await.unwrap();
    // P cancels; its live child keeps it holding.
    env.harness
        .commit(
            move |tx| async move {
                let found = tx.task(p).await?.expect("p");
                tx.set_task(with_abort(found, true, None))
            },
            ctx(),
        )
        .await
        .unwrap();
    {
        let harness = env.harness.clone();
        wait_for(|| {
            let harness = harness.clone();
            async move { record(&harness, keep).await.abort_requested }
        })
        .await;
    }
    let conversation = env.harness.conversation(c, ctx()).await.unwrap().unwrap();
    let late = create(
        &conversation,
        &env.tasks.hold,
        json!({"name": "late"}),
        in_conversation(),
    )
    .await;
    assert_eq!(finished(&env.harness, late).await, "aborted");
    assert_eq!(env.fx.runs.get("late"), 0);
    env.fx.open("abort.keep");
    assert_eq!(finished(&env.harness, p).await, "aborted");
    env.close().await;
}

#[tokio::test]
async fn keeps_a_chain_when_one_commit_ends_its_last_task_and_creates_new_work_below_it() {
    let env = Env::new().await;
    // Live P -> ended B -> conversation C with background task `old`, which keeps the chain known without holding B.
    let t = env.tasks.clone();
    let (p, b, c, old) = env
        .root
        .commit(
            move |tx| async move {
                let p = tx
                    .create_task(&t.hold, json!({"name": "p"}), in_conversation())
                    .await?;
                let b = tx
                    .create_task(&t.hold, json!({"name": "b"}), under(p))
                    .await?;
                let c = tx
                    .create_conversation(ConversationOwnership::Task(b))
                    .await?;
                let mut options = in_conversation_of(c.id);
                options.background = Some(true);
                let old = tx
                    .create_task(&t.hold, json!({"name": "old"}), options)
                    .await?;
                Ok((p, b, c.id, old))
            },
            ctx(),
        )
        .await
        .unwrap();
    env.fx.open("b");
    env.harness.wait_for_task(b, ctx()).await.unwrap();
    // One commit: the old task ends, which leaves nothing live below B, and a replacement starts in C.
    let hold = env.tasks.hold.clone();
    let replacement = env
        .harness
        .commit(
            move |tx| async move {
                let found = tx.task(old).await?.expect("old");
                let id = tx
                    .create_task(&hold, json!({"name": "new"}), in_conversation_of(c))
                    .await?;
                tx.set_task(with_state(
                    &found,
                    TaskState::Terminal {
                        outcome: TaskOutcome::Completed {
                            result: Value::Null,
                        },
                    },
                ))?;
                Ok(id)
            },
            ctx(),
        )
        .await
        .unwrap();
    // The chain stayed known through the publication, so P holds for the replacement.
    env.fx.open("p");
    wait_status(&env.harness, p, TaskStatus::Completing).await;
    env.fx.open("new");
    env.harness.wait_for_task(replacement, ctx()).await.unwrap();
    assert_eq!(finished(&env.harness, p).await, "completed");
    env.close().await;
}

#[tokio::test]
async fn rejects_a_terminal_commit_that_stages_work_below_a_forgotten_chain_and_a_child_of_its_own_task(
) {
    let env = Env::new().await;
    // Live P owns ended B, which owns conversation C: forgotten. P's terminal commit stages work in C and a child of
    // P, which the Transaction rejects, as P is ending. Nothing it staged may survive.
    let t = env.tasks.clone();
    let (p, b, c) = env
        .root
        .commit(
            move |tx| async move {
                let p = tx
                    .create_task(&t.rejected, json!({"into": 0}), in_conversation())
                    .await?;
                let b = tx
                    .create_task(&t.hold, json!({"name": "b"}), under(p))
                    .await?;
                let c = tx
                    .create_conversation(ConversationOwnership::Task(b))
                    .await?;
                Ok((p, b, c.id))
            },
            ctx(),
        )
        .await
        .unwrap();
    *env.fx.into.lock() = Some(c);
    env.fx.open("b");
    env.harness.wait_for_task(b, ctx()).await.unwrap();
    env.fx.open("rejected");
    {
        let fx = env.fx.clone();
        wait_for(|| {
            let fx = fx.clone();
            async move { !fx.rejections.lock().is_empty() }
        })
        .await;
    }
    // P is still running, and the conversation C holds no task.
    assert_eq!(
        record(&env.harness, p).await.state.status(),
        TaskStatus::Running
    );
    assert_eq!(env.fx.runs.get("staged"), 0);
    assert_eq!(env.fx.runs.get("child"), 0);
    env.harness.abort_task(p, ctx()).await.unwrap();
    assert_eq!(finished(&env.harness, p).await, "aborted");
    env.close().await;
}

#[tokio::test]
async fn withdraws_an_input_queued_two_ended_levels_below_an_owner_whose_intent_appears_later() {
    let env = Env::new().await;
    // Live P -> ended B -> ended A -> conversation C with no task, and a live child keeping P holding.
    let t = env.tasks.clone();
    let (p, b, c, keep) = env
        .root
        .commit(
            move |tx| async move {
                let p = tx
                    .create_task(&t.hold, json!({"name": "p"}), in_conversation())
                    .await?;
                let b = tx
                    .create_task(&t.hold, json!({"name": "b"}), under(p))
                    .await?;
                let a = tx
                    .create_task(&t.hold, json!({"name": "a"}), under(b))
                    .await?;
                let c = tx
                    .create_conversation(ConversationOwnership::Task(a))
                    .await?;
                let keep = tx
                    .create_task(&t.hold, json!({"name": "keep"}), under(p))
                    .await?;
                Ok((p, b, c.id, keep))
            },
            ctx(),
        )
        .await
        .unwrap();
    env.fx.open("a");
    env.fx.open("b");
    env.harness.wait_for_task(b, ctx()).await.unwrap();
    let conversation = env.harness.conversation(c, ctx()).await.unwrap().unwrap();
    busy(&conversation, keep).await;
    // Queued while nothing cancels.
    let queued = conversation
        .submit(SubmissionDraft::input("later"), ctx())
        .await
        .unwrap()
        .id;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert_eq!(
        env.harness
            .submission(queued, ctx())
            .await
            .unwrap()
            .unwrap()
            .status(ctx())
            .await
            .unwrap()
            .status,
        SubmissionStatus::Queued
    );
    // P fails while its child runs: it holds the failed outcome, which is cancellation intent.
    env.harness
        .commit(
            move |tx| async move {
                let found = tx.task(p).await?.expect("p");
                tx.set_task(with_state(
                    &found,
                    TaskState::Completing {
                        outcome: TaskOutcome::Failed {
                            error: TaskOutcomeError {
                                message: "x".into(),
                                detail: None,
                            },
                            result: None,
                        },
                    },
                ))
            },
            ctx(),
        )
        .await
        .unwrap();
    let harness = env.harness.clone();
    wait_for(|| {
        let harness = harness.clone();
        async move {
            harness
                .submission(queued, ctx())
                .await
                .unwrap()
                .unwrap()
                .status(ctx())
                .await
                .unwrap()
                .status
                == SubmissionStatus::Unanswered
        }
    })
    .await;
    let settled = harness
        .submission(queued, ctx())
        .await
        .unwrap()
        .unwrap()
        .status(ctx())
        .await
        .unwrap();
    assert_eq!(settled.reason.as_deref(), Some("aborted"));
    env.close().await;
}

// A wait on an ended task closes no cycle (#10411), also when the ended task owns the waiter's conversation and the
// scheduler forgot it: the wait resumes at once.
#[tokio::test]
async fn lets_a_task_wait_on_a_forgotten_ended_owner() {
    let env = Env::new().await;
    let hold = env.tasks.hold.clone();
    let (b, c) = env
        .root
        .commit(
            move |tx| async move {
                let b = tx
                    .create_task(&hold, json!({"name": "b"}), in_conversation())
                    .await?;
                let c = tx
                    .create_conversation(ConversationOwnership::Task(b))
                    .await?;
                Ok((b, c.id))
            },
            ctx(),
        )
        .await
        .unwrap();
    env.fx.open("b");
    env.harness.wait_for_task(b, ctx()).await.unwrap();
    let conversation = env.harness.conversation(c, ctx()).await.unwrap().unwrap();
    let waiter = create(
        &conversation,
        &env.tasks.waiter,
        json!({"on": [b]}),
        in_conversation(),
    )
    .await;
    let settled = env.harness.wait_for_task(waiter, ctx()).await.unwrap();
    assert_eq!(
        outcome_of(&settled),
        TaskOutcome::Completed {
            result: Value::Null
        }
    );
    env.close().await;
}
