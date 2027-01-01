//! Port of `test/harness-ownership.test.ts`: the ownership tree of tasks and conversations, cancellation cascades,
//! idle traversal, derived marks after a crash or reopen, and owned conversations of tools and supervisors.
//!
//! Not ported (reason):
//! - "keeps ownership queries off finished subtrees" counts `Set.prototype` iterations (JS-only, and it measures the
//!   downward index, H3). Its behavior (many ended chains under a live owner, the owner then completes) is kept
//!   without the counter.
//! - "finalizes many held siblings that end together in one pass": the `Set` iteration counter is dropped (same
//!   reason); the behavior is kept with 300 siblings.
//! - "tracks ownership chains deeper than the call stack": the Rust walks are loops, so there is no stack to overflow,
//!   but without a downward index each ownership question costs a walk per live task (H3), which makes a 20,000-deep
//!   chain quadratic; it runs with a depth of 400.
//! - Every `openNodeSqliteStorage` reopen uses `MemoryStorage::reopen` (the scheduler state is in memory either
//!   way; SQLite itself is covered by `sqlite_storage.rs`).
//! - The slow abort handler of the gated `Hold` task also stops when its invocation is signalled (close). The TS
//!   handler ignores its signal and relies on close racing the abort reservation; here the reservation may win that
//!   race, and an ignoring handler would make `close()` wait forever.

mod harness_boundary_support;
mod harness_support;
mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use harness_boundary_support::*;
use harness_support::{
    assistant, assistant_calls, install, memory, open, open_chat, setup, wait_for, Setup, Step,
};
use parking_lot::Mutex;
use pi_chord::context::with_cancel;
use pi_durable::harness::agent::configure;
use pi_durable::harness::live::{live_doc, update_live, LiveState, RunState};
use pi_durable::harness::scheduler::AbortTaskResult;
use pi_durable::harness::{
    define_task, AgentChange, BoundSubmission, Change, Conversation, ConversationAbortOptions,
    ConversationHandle, Extension, Harness, ModelRef, NextTaskState, Replay, SubmissionDraft, Task,
    ToolExecutionResult, ToolRegistration,
};
use pi_durable::ids::{ConversationId, SubmissionId, TaskId};
use pi_durable::session::{create_session, SessionOptions};
use pi_durable::types::{
    ConversationOwnership, ConversationQuery, JoinPolicy, SessionEnd, SubmissionStatus,
    TaskAbortReason, TaskOptions, TaskOutcome, TaskOutcomeError, TaskOwnership, TaskState,
    TaskStatus,
};
use pi_durable::Error;
use serde_json::{json, Value};
use support::ControlledStorage;

use pi_durable::types::{EntryDraft, Storage, StorageWrite};

use harness_support::ctx;

/// Outcome a held task commits once its gate opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ending {
    Completed,
    Failed,
}

#[derive(Clone)]
struct Fx {
    gates: Gates<Ending>,
    runs: Counts,
}

impl Fx {
    fn new() -> Fx {
        Fx {
            gates: Gates::new(),
            runs: Counts::new(),
        }
    }

    fn open(&self, name: &str, ending: Ending) {
        self.gates.open(name, ending);
    }

    fn done(&self, name: &str) {
        self.gates.open(name, Ending::Completed);
    }
}

fn name_of(task: &TaskRecord) -> String {
    task.input["name"].as_str().expect("task name").to_owned()
}

use pi_durable::types::TaskRecord;

/// Holds until its named gate opens or it is aborted. With `slowAbort`, its abort handler first waits for the gate
/// `abort.<name>`.
fn hold_task(fx: &Fx) -> Task {
    let (run_fx, abort_fx) = (fx.clone(), fx.clone());
    define_task(
        "test.hold",
        1,
        |_| Ok(json!({"phase": "hold"})),
        move |task, runtime, context| {
            let fx = abort_fx.clone();
            async move {
                if task.input["slowAbort"] == json!(true) {
                    let signal = runtime.signal();
                    let gate = format!("abort.{}", name_of(&task));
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
            let ending = tokio::select! {
                ending = fx.gates.wait(&name) => ending,
                _ = signal.wait() => return Err(Error::msg("aborted")),
            };
            let next = match ending {
                Ending::Completed => completed_next(Value::Null),
                Ending::Failed => failed_next("gate failed"),
            };
            runtime
                .commit(move |_, _| async move { Ok(Some(next)) }, &context)
                .await
        }
    })
    .build()
}

/// Waits on the tasks in its input, then completes; its abort handler ends it `aborted`.
fn waiter_task() -> Task {
    define_task(
        "test.waiter",
        1,
        |_| Ok(json!({"phase": "wait"})),
        |_task, runtime, context| async move {
            runtime
                .commit(|_, _| async { Ok(Some(aborted_next(None))) }, &context)
                .await
        },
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

/// Tries to create, in the commit that ends it, a conversation it owns with a held task in it.
fn spawner_task(hold: Task) -> Task {
    define_task(
        "test.spawner",
        1,
        |_| Ok(json!({"phase": "spawn"})),
        |_task, runtime, context| async move {
            runtime
                .commit(|_, _| async { Ok(Some(aborted_next(None))) }, &context)
                .await
        },
    )
    .phase("spawn", move |task, runtime, context| {
        let hold = hold.clone();
        async move {
            let id = task.id;
            let name = name_of(&task);
            runtime
                .commit(
                    move |tx, _| async move {
                        let child = tx
                            .create_conversation(ConversationOwnership::Task(id))
                            .await?;
                        let mut options = TaskOptions::new(TaskOwnership::Conversation);
                        options.conversation_id = Some(child.id);
                        tx.create_task(&hold, json!({"name": name}), options)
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

/// Never registered: aborting it can only orphan it.
fn unregistered_task() -> Task {
    define_task(
        "test.unregistered",
        1,
        |_| Ok(json!({"phase": "hold"})),
        |_task, _runtime, _context| async { Ok(()) },
    )
    .phase("hold", |_task, _runtime, _context| async { Ok(()) })
    .build()
}

#[derive(Clone)]
struct Tasks {
    hold: Task,
    waiter: Task,
    spawner: Task,
}

struct Env {
    fx: Fx,
    setup: Setup,
    tasks: Tasks,
    harness: Harness,
    root: Conversation,
}

impl Env {
    async fn new() -> Env {
        Env::on(memory()).await
    }

    async fn on(storage: Arc<dyn Storage>) -> Env {
        let fx = Fx::new();
        let setup = setup();
        let hold = hold_task(&fx);
        let tasks = Tasks {
            hold: hold.clone(),
            waiter: waiter_task(),
            spawner: spawner_task(hold),
        };
        install(
            &setup.registry,
            Extension::new("tasks")
                .with_task(tasks.hold.clone())
                .with_task(tasks.waiter.clone())
                .with_task(tasks.spawner.clone()),
        );
        let (harness, root) = boot(storage, &setup).await;
        Env {
            fx,
            setup,
            tasks,
            harness,
            root,
        }
    }

    /// Open a new Harness over `storage` with the same registry and gates.
    async fn reopened(self, storage: Arc<dyn Storage>) -> Env {
        let (harness, root) = boot(storage, &self.setup).await;
        Env {
            harness,
            root,
            ..self
        }
    }

    async fn close(&self) {
        self.harness.close(ctx()).await.unwrap();
    }
}

async fn boot(storage: Arc<dyn Storage>, setup: &Setup) -> (Harness, Conversation) {
    let harness = open(storage, setup).await;
    let root = harness.root(None, ctx()).await.unwrap();
    harness.resume().unwrap();
    (harness, root)
}

struct Tree {
    owner: TaskId,
    child: ConversationId,
    inner: TaskId,
}

#[derive(Default, Clone, Copy)]
struct ChildOptions {
    background: bool,
    slow_inner: bool,
    slow_owner: bool,
}

fn child_options(options: ChildOptions) -> impl Fn() -> ChildOptions {
    move || options
}

/// In `parent`, stage task `owner` and a conversation it owns holding task `inner`, in one commit.
async fn owned_child(env: &Env, parent: &Conversation, name: &str, options: ChildOptions) -> Tree {
    let hold = env.tasks.hold.clone();
    let name = name.to_owned();
    parent
        .commit(
            move |tx| async move {
                let mut owner_input = json!({"name": name});
                if options.slow_owner {
                    owner_input["slowAbort"] = json!(true);
                }
                let mut owner_options = TaskOptions::new(TaskOwnership::Conversation);
                owner_options.background = Some(options.background);
                let owner = tx.create_task(&hold, owner_input, owner_options).await?;
                let child = tx
                    .create_conversation(ConversationOwnership::Task(owner))
                    .await?;
                let mut inner_input = json!({"name": format!("{name}.inner")});
                if options.slow_inner {
                    inner_input["slowAbort"] = json!(true);
                }
                let mut inner_options = TaskOptions::new(TaskOwnership::Conversation);
                inner_options.conversation_id = Some(child.id);
                let inner = tx.create_task(&hold, inner_input, inner_options).await?;
                Ok(Tree {
                    owner,
                    child: child.id,
                    inner,
                })
            },
            ctx(),
        )
        .await
        .unwrap()
}

/// Create a held task named `name` in `conversation`.
async fn create_hold(
    env: &Env,
    conversation: &Conversation,
    name: &str,
    slow_abort: bool,
) -> TaskId {
    let hold = env.tasks.hold.clone();
    let mut input = json!({"name": name});
    if slow_abort {
        input["slowAbort"] = json!(true);
    }
    conversation
        .commit(
            move |tx| async move {
                tx.create_task(&hold, input, TaskOptions::new(TaskOwnership::Conversation))
                    .await
            },
            ctx(),
        )
        .await
        .unwrap()
}

/// Mark a conversation busy with `task` standing in for its run, so submissions queue.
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

async fn record(harness: &Harness, id: TaskId) -> TaskRecord {
    harness
        .get_task(id, ctx())
        .await
        .unwrap()
        .expect("task exists")
}

async fn status(harness: &Harness, id: TaskId) -> TaskStatus {
    record(harness, id).await.state.status()
}

async fn wait_status(harness: &Harness, id: TaskId, expected: TaskStatus) {
    let harness = harness.clone();
    wait_for(|| {
        let harness = harness.clone();
        async move { status(&harness, id).await == expected }
    })
    .await;
}

async fn wait_abort_marked(harness: &Harness, id: TaskId) {
    let harness = harness.clone();
    wait_for(|| {
        let harness = harness.clone();
        async move { record(&harness, id).await.abort_requested }
    })
    .await;
}

/// The outcome status of `id` once it is terminal.
async fn finished(harness: &Harness, id: TaskId) -> &'static str {
    outcome_status(&harness.wait_for_task(id, ctx()).await.unwrap())
}

async fn submission_record(
    harness: &Harness,
    id: SubmissionId,
) -> pi_durable::types::SubmissionRecord {
    harness
        .submission(id, ctx())
        .await
        .unwrap()
        .expect("submission")
        .status(ctx())
        .await
        .unwrap()
}

/// A write that affects model context, so it queues while busy; a data-only write would be appended at once.
fn queued_note(text: &str) -> SubmissionDraft {
    let mut entry = EntryDraft::new("note");
    entry.model = Some(vec![
        json!({"role": "user", "content": text, "timestamp": 0}),
    ]);
    SubmissionDraft::write(entry)
}

fn set_state(record: &TaskRecord, state: TaskState) -> TaskRecord {
    let mut next = record.clone();
    next.state = state;
    next
}

#[tokio::test]
async fn keeps_a_conversation_busy_while_its_owned_foreground_subtree_has_live_work_holding_the_completed_owner(
) {
    let env = Env::new().await;
    let tree = owned_child(&env, &env.root, "owner", ChildOptions::default()).await;
    env.fx.done("owner");
    wait_status(&env.harness, tree.owner, TaskStatus::Completing).await;
    let (root, harness) = (env.root.clone(), env.harness.clone());
    let idle = spawn(async move { root.wait_for_idle(ctx()).await });
    let harness_idle = spawn(async move { harness.wait_for_idle(ctx()).await });
    assert!(!settled(&idle).await);
    assert!(!settled(&harness_idle).await);
    env.fx.done("owner.inner");
    join(idle).await.unwrap();
    join(harness_idle).await.unwrap();
    assert_eq!(finished(&env.harness, tree.owner).await, "completed");
    env.close().await;
}

#[tokio::test]
async fn holds_an_owner_for_work_in_a_conversation_its_ended_child_task_owns() {
    let env = Env::new().await;
    let hold = env.tasks.hold.clone();
    let (owner, child, conversation) = env
        .root
        .commit(
            move |tx| async move {
                let owner = tx
                    .create_task(
                        &hold,
                        json!({"name": "owner"}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await?;
                let child = tx
                    .create_task(
                        &hold,
                        json!({"name": "child"}),
                        TaskOptions::new(TaskOwnership::Task(owner)),
                    )
                    .await?;
                let conversation = tx
                    .create_conversation(ConversationOwnership::Task(child))
                    .await?;
                Ok((owner, child, conversation.id))
            },
            ctx(),
        )
        .await
        .unwrap();
    env.fx.done("child");
    assert_eq!(finished(&env.harness, child).await, "completed");
    // The ended child's conversation still belongs to the owner above it.
    let handle = env
        .harness
        .conversation(conversation, ctx())
        .await
        .unwrap()
        .unwrap();
    create_hold(&env, &handle, "late", false).await;
    env.fx.done("owner");
    wait_status(&env.harness, owner, TaskStatus::Completing).await;
    env.fx.done("late");
    assert_eq!(finished(&env.harness, owner).await, "completed");
    env.close().await;
}

#[tokio::test]
async fn cascades_through_ended_tasks_into_an_owned_background_subtree_when_aborting_across_background(
) {
    let env = Env::new().await;
    // root conversation -> A -> B -> conversation -> background C -> D
    let hold = env.tasks.hold.clone();
    let (a, c, d) = env
        .root
        .commit(
            move |tx| async move {
                let a = tx
                    .create_task(
                        &hold,
                        json!({"name": "a"}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await?;
                let b = tx
                    .create_task(
                        &hold,
                        json!({"name": "b"}),
                        TaskOptions::new(TaskOwnership::Task(a)),
                    )
                    .await?;
                let conversation = tx
                    .create_conversation(ConversationOwnership::Task(b))
                    .await?;
                let mut options = TaskOptions::new(TaskOwnership::Conversation);
                options.conversation_id = Some(conversation.id);
                options.background = Some(true);
                let c = tx.create_task(&hold, json!({"name": "c"}), options).await?;
                let d = tx
                    .create_task(
                        &hold,
                        json!({"name": "d"}),
                        TaskOptions::new(TaskOwnership::Task(c)),
                    )
                    .await?;
                Ok((a, c, d))
            },
            ctx(),
        )
        .await
        .unwrap();
    env.fx.done("b");
    env.fx.done("a");
    assert_eq!(finished(&env.harness, a).await, "completed");
    env.root
        .abort(ctx(), ConversationAbortOptions { background: true })
        .await
        .unwrap();
    for id in [c, d] {
        assert_eq!(finished(&env.harness, id).await, "aborted");
    }
    env.close().await;
}

#[tokio::test]
async fn keeps_ownership_queries_off_finished_subtrees() {
    let env = Env::new().await;
    // Ended chains under a live owner, each ending in an empty owned conversation.
    let owner = create_hold(&env, &env.root, "owner", false).await;
    let chains = 50;
    let mut tasks = Vec::new();
    for n in 0..chains {
        let hold = env.tasks.hold.clone();
        let ids = env
            .root
            .commit(
                move |tx| async move {
                    let first = tx
                        .create_task(
                            &hold,
                            json!({"name": format!("c{n}.0")}),
                            TaskOptions::new(TaskOwnership::Task(owner)),
                        )
                        .await?;
                    let second = tx
                        .create_task(
                            &hold,
                            json!({"name": format!("c{n}.1")}),
                            TaskOptions::new(TaskOwnership::Task(first)),
                        )
                        .await?;
                    tx.create_conversation(ConversationOwnership::Task(second))
                        .await?;
                    Ok(vec![first, second])
                },
                ctx(),
            )
            .await
            .unwrap();
        tasks.extend(ids);
    }
    for n in 0..chains {
        env.fx.done(&format!("c{n}.1"));
        env.fx.done(&format!("c{n}.0"));
    }
    for id in tasks {
        env.harness.wait_for_task(id, ctx()).await.unwrap();
    }
    env.fx.done("owner");
    assert_eq!(finished(&env.harness, owner).await, "completed");
    env.close().await;
}

#[tokio::test]
async fn tracks_ownership_chains_far_deeper_than_a_walk_of_a_few_links() {
    let env = Env::new().await;
    // Each task owns the next, created in one commit above a live leaf; they end top-down and hold.
    let depth = 400;
    let hold = env.tasks.hold.clone();
    let (top, leaf) = env
        .root
        .commit(
            move |tx| async move {
                let top = tx
                    .create_task(
                        &hold,
                        json!({"name": "top"}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await?;
                let mut owner = top;
                for n in 0..depth {
                    owner = tx
                        .create_task(
                            &hold,
                            json!({"name": format!("link{n}")}),
                            TaskOptions::new(TaskOwnership::Task(owner)),
                        )
                        .await?;
                }
                let leaf = tx
                    .create_task(
                        &hold,
                        json!({"name": "leaf"}),
                        TaskOptions::new(TaskOwnership::Task(owner)),
                    )
                    .await?;
                Ok((top, leaf))
            },
            ctx(),
        )
        .await
        .unwrap();
    for n in 0..depth {
        env.fx.done(&format!("link{n}"));
    }
    env.fx.done("top");
    wait_status(&env.harness, top, TaskStatus::Completing).await;
    env.fx.done("leaf");
    assert_eq!(finished(&env.harness, leaf).await, "completed");
    assert_eq!(finished(&env.harness, top).await, "completed");
    env.close().await;
}

/// Live P owns B, which owns A, which owns the empty conversation C; B and A end.
async fn bridge_tree(env: &Env) -> (TaskId, TaskId, TaskId, ConversationId) {
    let hold = env.tasks.hold.clone();
    env.root
        .commit(
            move |tx| async move {
                let p = tx
                    .create_task(
                        &hold,
                        json!({"name": "p"}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await?;
                let b = tx
                    .create_task(
                        &hold,
                        json!({"name": "b"}),
                        TaskOptions::new(TaskOwnership::Task(p)),
                    )
                    .await?;
                let a = tx
                    .create_task(
                        &hold,
                        json!({"name": "a"}),
                        TaskOptions::new(TaskOwnership::Task(b)),
                    )
                    .await?;
                let c = tx
                    .create_conversation(ConversationOwnership::Task(a))
                    .await?;
                Ok((p, a, b, c.id))
            },
            ctx(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn holds_an_owner_for_work_created_below_ended_tasks_after_a_reopen() {
    let storage = memory();
    let env = Env::on(storage.clone()).await;
    let (p, a, b, c) = bridge_tree(&env).await;
    env.fx.done("a");
    env.fx.done("b");
    env.harness.wait_for_task(a, ctx()).await.unwrap();
    env.harness.wait_for_task(b, ctx()).await.unwrap();
    env.close().await;
    // After reopen, B and A are known only once a chain load reads them.
    storage.reopen();
    let env = env.reopened(storage.clone()).await;
    let conversation = env.harness.conversation(c, ctx()).await.unwrap().unwrap();
    let d = create_hold(&env, &conversation, "d", false).await;
    env.fx.done("p");
    wait_status(&env.harness, p, TaskStatus::Completing).await;
    env.fx.done("d");
    assert_eq!(finished(&env.harness, d).await, "completed");
    assert_eq!(finished(&env.harness, p).await, "completed");
    env.close().await;
}

#[tokio::test]
async fn holds_an_owner_for_work_created_later_below_ended_tasks_without_a_reopen() {
    let env = Env::new().await;
    let (p, a, b, c) = bridge_tree(&env).await;
    let _ = a;
    env.fx.done("a");
    env.fx.done("b");
    env.harness.wait_for_task(b, ctx()).await.unwrap();
    let conversation = env.harness.conversation(c, ctx()).await.unwrap().unwrap();
    let d = create_hold(&env, &conversation, "d", false).await;
    env.fx.done("p");
    wait_status(&env.harness, p, TaskStatus::Completing).await;
    env.fx.done("d");
    assert_eq!(finished(&env.harness, d).await, "completed");
    assert_eq!(finished(&env.harness, p).await, "completed");
    env.close().await;
}

/// Live P owns `depth` ended tasks in a chain, the last owning conversation C, empty when they ended. Work started in
/// C later is still P's: every case below must reach it through the ended tasks.
async fn ended_bridge(depth: usize) -> (Env, TaskId, Conversation) {
    let env = Env::new().await;
    let hold = env.tasks.hold.clone();
    let (p, links, c) = env
        .root
        .commit(
            move |tx| async move {
                let p = tx
                    .create_task(
                        &hold,
                        json!({"name": "p", "slowAbort": true}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await?;
                let mut links = Vec::new();
                let mut owner = p;
                for n in 0..depth {
                    owner = tx
                        .create_task(
                            &hold,
                            json!({"name": format!("link{n}")}),
                            TaskOptions::new(TaskOwnership::Task(owner)),
                        )
                        .await?;
                    links.push(owner);
                }
                let c = tx
                    .create_conversation(ConversationOwnership::Task(owner))
                    .await?;
                Ok((p, links, c.id))
            },
            ctx(),
        )
        .await
        .unwrap();
    for n in (0..depth).rev() {
        env.fx.done(&format!("link{n}"));
    }
    for id in links {
        env.harness.wait_for_task(id, ctx()).await.unwrap();
    }
    let conversation = env.harness.conversation(c, ctx()).await.unwrap().unwrap();
    (env, p, conversation)
}

async fn aborts_work_below_ended_tasks_with_their_live_owner(depth: usize) {
    let (env, p, c) = ended_bridge(depth).await;
    let d = create_hold(&env, &c, "d", false).await;
    env.harness.abort_task(p, ctx()).await.unwrap();
    assert_eq!(finished(&env.harness, d).await, "aborted");
    // P's abort handler ran only after D ended.
    env.fx.done("abort.p");
    assert_eq!(finished(&env.harness, p).await, "aborted");
    env.close().await;
}

async fn keeps_the_root_busy_and_aborts_work_below_ended_tasks(depth: usize) {
    let (env, p, c) = ended_bridge(depth).await;
    env.fx.done("p");
    env.harness.wait_for_task(p, ctx()).await.unwrap();
    // P has ended: D and D2 hang below ended tasks only, and are still the root conversation's work.
    let d = create_hold(&env, &c, "d", false).await;
    let d2 = create_hold(&env, &c, "d2", false).await;
    let (root, harness) = (env.root.clone(), env.harness.clone());
    let idle = spawn(async move { root.wait_for_idle(ctx()).await });
    let harness_idle = spawn(async move { harness.wait_for_idle(ctx()).await });
    assert!(!settled(&idle).await);
    assert!(!settled(&harness_idle).await);
    env.root.abort(ctx(), Default::default()).await.unwrap();
    for id in [d, d2] {
        assert_eq!(finished(&env.harness, id).await, "aborted");
    }
    join(idle).await.unwrap();
    join(harness_idle).await.unwrap();
    env.close().await;
}

#[tokio::test]
async fn aborts_work_below_2_ended_tasks_with_their_live_owner_which_waits_for_it() {
    aborts_work_below_ended_tasks_with_their_live_owner(2).await;
}

#[tokio::test]
async fn aborts_work_below_5_ended_tasks_with_their_live_owner_which_waits_for_it() {
    aborts_work_below_ended_tasks_with_their_live_owner(5).await;
}

#[tokio::test]
async fn keeps_the_root_busy_and_aborts_with_it_work_below_2_ended_tasks() {
    keeps_the_root_busy_and_aborts_work_below_ended_tasks(2).await;
}

#[tokio::test]
async fn keeps_the_root_busy_and_aborts_with_it_work_below_5_ended_tasks() {
    keeps_the_root_busy_and_aborts_work_below_ended_tasks(5).await;
}

#[tokio::test]
async fn reaches_work_below_ended_tasks_across_two_owned_conversations() {
    let env = Env::new().await;
    // Live P -> ended B -> conversation C -> ended X -> ended A -> conversation C2; work starts in C2 later. X owns no
    // conversation, only the task A, so only owning a known task keeps it.
    let hold = env.tasks.hold.clone();
    let (p, b, c2) = env
        .root
        .commit(
            move |tx| async move {
                let p = tx
                    .create_task(
                        &hold,
                        json!({"name": "p"}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await?;
                let b = tx
                    .create_task(
                        &hold,
                        json!({"name": "b"}),
                        TaskOptions::new(TaskOwnership::Task(p)),
                    )
                    .await?;
                let c = tx
                    .create_conversation(ConversationOwnership::Task(b))
                    .await?;
                let mut options = TaskOptions::new(TaskOwnership::Conversation);
                options.conversation_id = Some(c.id);
                let x = tx.create_task(&hold, json!({"name": "x"}), options).await?;
                let a = tx
                    .create_task(
                        &hold,
                        json!({"name": "a"}),
                        TaskOptions::new(TaskOwnership::Task(x)),
                    )
                    .await?;
                let c2 = tx
                    .create_conversation(ConversationOwnership::Task(a))
                    .await?;
                Ok((p, b, c2.id))
            },
            ctx(),
        )
        .await
        .unwrap();
    env.fx.done("a");
    env.fx.done("x");
    env.fx.done("b");
    env.harness.wait_for_task(b, ctx()).await.unwrap();
    let c2 = env.harness.conversation(c2, ctx()).await.unwrap().unwrap();
    let d = create_hold(&env, &c2, "d", false).await;
    env.fx.done("p");
    wait_status(&env.harness, p, TaskStatus::Completing).await;
    let root = env.root.clone();
    let idle = spawn(async move { root.wait_for_idle(ctx()).await });
    assert!(!settled(&idle).await);
    env.root.abort(ctx(), Default::default()).await.unwrap();
    assert_eq!(finished(&env.harness, d).await, "aborted");
    assert_eq!(finished(&env.harness, p).await, "completed");
    join(idle).await.unwrap();
    env.close().await;
}

async fn frees_an_owner_once_the_last_work_below_ended_tasks_ends_after_a_background_task(
    completes: bool,
) {
    let env = Env::new().await;
    // Live P owns B, which owns A, which owns conversation C with background Z and, later, foreground D.
    let hold = env.tasks.hold.clone();
    let (p, b, c, z) = env
        .root
        .commit(
            move |tx| async move {
                let p = tx
                    .create_task(
                        &hold,
                        json!({"name": "p"}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await?;
                let b = tx
                    .create_task(
                        &hold,
                        json!({"name": "b"}),
                        TaskOptions::new(TaskOwnership::Task(p)),
                    )
                    .await?;
                let a = tx
                    .create_task(
                        &hold,
                        json!({"name": "a"}),
                        TaskOptions::new(TaskOwnership::Task(b)),
                    )
                    .await?;
                let c = tx
                    .create_conversation(ConversationOwnership::Task(a))
                    .await?;
                let mut options = TaskOptions::new(TaskOwnership::Conversation);
                options.conversation_id = Some(c.id);
                options.background = Some(true);
                let z = tx.create_task(&hold, json!({"name": "z"}), options).await?;
                Ok((p, b, c.id, z))
            },
            ctx(),
        )
        .await
        .unwrap();
    env.fx.done("a");
    env.fx.done("b");
    env.harness.wait_for_task(b, ctx()).await.unwrap();
    let conversation = env.harness.conversation(c, ctx()).await.unwrap().unwrap();
    let d = create_hold(&env, &conversation, "d", true).await;
    if completes {
        env.fx.done("p");
        wait_status(&env.harness, p, TaskStatus::Completing).await;
    } else {
        // P waits for D's abort before its own abort handler runs.
        env.harness.abort_task(p, ctx()).await.unwrap();
        wait_abort_marked(&env.harness, d).await;
    }
    // Z ends first, D last.
    env.fx.done("z");
    env.harness.wait_for_task(z, ctx()).await.unwrap();
    if completes {
        env.fx.done("d");
    } else {
        env.fx.done("abort.d");
    }
    env.harness.wait_for_task(d, ctx()).await.unwrap();
    let expected = if completes { "completed" } else { "aborted" };
    assert_eq!(finished(&env.harness, p).await, expected);
    env.close().await;
}

#[tokio::test]
async fn frees_an_owner_that_completes_once_the_last_work_below_ended_tasks_ends_after_a_background_task(
) {
    frees_an_owner_once_the_last_work_below_ended_tasks_ends_after_a_background_task(true).await;
}

#[tokio::test]
async fn frees_an_owner_that_is_aborted_once_the_last_work_below_ended_tasks_ends_after_a_background_task(
) {
    frees_an_owner_once_the_last_work_below_ended_tasks_ends_after_a_background_task(false).await;
}

#[tokio::test]
async fn finalizes_many_held_siblings_that_end_together_in_one_pass() {
    let env = Env::new().await;
    // Top holds many held children, each holding one live leaf; the leaves end in one commit.
    let count = 300usize;
    let hold = env.tasks.hold.clone();
    let (top, leaves) = env
        .root
        .commit(
            move |tx| async move {
                let top = tx
                    .create_task(
                        &hold,
                        json!({"name": "top"}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await?;
                let mut siblings = Vec::new();
                for n in 0..count {
                    siblings.push(
                        tx.create_task(
                            &hold,
                            json!({"name": format!("s{n}")}),
                            TaskOptions::new(TaskOwnership::Task(top)),
                        )
                        .await?,
                    );
                }
                // Leaves in reverse sibling order: the last sibling is freed first.
                let mut leaves = Vec::new();
                for n in (0..count).rev() {
                    leaves.push(
                        tx.create_task(
                            &hold,
                            json!({"name": format!("l{n}")}),
                            TaskOptions::new(TaskOwnership::Task(siblings[n])),
                        )
                        .await?,
                    );
                }
                Ok((top, leaves))
            },
            ctx(),
        )
        .await
        .unwrap();
    for n in 0..count {
        env.fx.done(&format!("s{n}"));
    }
    env.fx.done("top");
    wait_status(&env.harness, top, TaskStatus::Completing).await;
    env.root
        .commit(
            move |tx| async move {
                // Reads before the first write.
                let mut records = Vec::new();
                for id in &leaves {
                    records.push(tx.task(*id).await?.expect("leaf"));
                }
                for record in records {
                    tx.set_task(set_state(
                        &record,
                        TaskState::Terminal {
                            outcome: TaskOutcome::Completed {
                                result: Value::Null,
                            },
                        },
                    ))?;
                }
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(finished(&env.harness, top).await, "completed");
    env.close().await;
}

// Pins the Transaction rule that a conversation cannot be created in the commit that ends its owner task.
#[tokio::test]
async fn rejects_a_conversation_created_in_the_commit_that_ends_its_owner_task() {
    let env = Env::new().await;
    let spawner = spawner_input(&env, "spawned").await;
    let settled = env.harness.wait_for_task(spawner, ctx()).await.unwrap();
    match outcome_of(&settled) {
        TaskOutcome::Faulted { error } => {
            let expected = [
                format!("Conversation owner task {spawner} is completing"),
                format!("Conversation owner task {spawner} is terminal"),
            ];
            assert!(expected.contains(&error.message), "{}", error.message);
        }
        other => panic!("expected faulted, got {other:?}"),
    }
    env.close().await;
}

async fn spawner_input(env: &Env, name: &str) -> TaskId {
    let spawner = env.tasks.spawner.clone();
    let name = name.to_owned();
    env.root
        .commit(
            move |tx| async move {
                tx.create_task(
                    &spawner,
                    json!({"name": name}),
                    TaskOptions::new(TaskOwnership::Conversation),
                )
                .await
            },
            ctx(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn stops_idle_traversal_at_a_background_owner() {
    let env = Env::new().await;
    let tree = owned_child(
        &env,
        &env.root,
        "background",
        ChildOptions {
            background: true,
            ..Default::default()
        },
    )
    .await;
    env.root.wait_for_idle(ctx()).await.unwrap();
    env.harness.wait_for_idle(ctx()).await.unwrap();
    // The background child is its own scope.
    let child = env
        .harness
        .conversation(tree.child, ctx())
        .await
        .unwrap()
        .unwrap();
    let child_for_wait = child.clone();
    let idle = spawn(async move { child_for_wait.wait_for_idle(ctx()).await });
    assert!(!settled(&idle).await);
    child.abort(ctx(), Default::default()).await.unwrap();
    join(idle).await.unwrap();
    env.close().await;
}

#[tokio::test]
async fn cascades_an_abort_mark_to_the_owned_foreground_subtree_and_withdraws_its_queued_inputs() {
    let env = Env::new().await;
    let tree = owned_child(&env, &env.root, "owner", ChildOptions::default()).await;
    let nested = env
        .harness
        .conversation(tree.child, ctx())
        .await
        .unwrap()
        .unwrap();
    let deeper = owned_child(&env, &nested, "deeper", ChildOptions::default()).await;
    let shielded = owned_child(
        &env,
        &nested,
        "shielded",
        ChildOptions {
            background: true,
            ..Default::default()
        },
    )
    .await;
    // Busy conversations queue submissions; the inner task stands in for the child's run.
    busy(&nested, tree.inner).await;
    let queued = nested
        .submit(SubmissionDraft::input("later"), ctx())
        .await
        .unwrap()
        .id;
    assert_eq!(
        env.harness.abort_task(tree.owner, ctx()).await.unwrap(),
        AbortTaskResult::Marked
    );
    for id in [tree.owner, tree.inner, deeper.owner, deeper.inner] {
        assert_eq!(finished(&env.harness, id).await, "aborted");
    }
    // A nested background owner is a boundary.
    assert_ne!(
        status(&env.harness, shielded.owner).await,
        TaskStatus::Terminal
    );
    assert_ne!(
        status(&env.harness, shielded.inner).await,
        TaskStatus::Terminal
    );
    let settled = submission_record(&env.harness, queued).await;
    assert_eq!(settled.status, SubmissionStatus::Unanswered);
    assert_eq!(settled.reason.as_deref(), Some("aborted"));
    env.harness.abort_task(shielded.owner, ctx()).await.unwrap();
    env.close().await;
}

#[tokio::test]
async fn cascades_a_failed_owner_but_not_a_completed_one() {
    let env = Env::new().await;
    let failed = owned_child(&env, &env.root, "failed", ChildOptions::default()).await;
    let completed = owned_child(&env, &env.root, "done", ChildOptions::default()).await;
    env.fx.open("failed", Ending::Failed);
    env.fx.done("done");
    assert_eq!(finished(&env.harness, failed.inner).await, "aborted");
    assert_eq!(finished(&env.harness, failed.owner).await, "failed");
    wait_status(&env.harness, completed.owner, TaskStatus::Completing).await;
    assert_ne!(
        status(&env.harness, completed.inner).await,
        TaskStatus::Terminal
    );
    env.fx.done("done.inner");
    assert_eq!(finished(&env.harness, completed.owner).await, "completed");
    env.close().await;
}

#[tokio::test]
async fn aborts_a_background_task_directly_with_its_ordinary_subtree() {
    let env = Env::new().await;
    let tree = owned_child(
        &env,
        &env.root,
        "background",
        ChildOptions {
            background: true,
            ..Default::default()
        },
    )
    .await;
    env.harness.abort_task(tree.owner, ctx()).await.unwrap();
    assert_eq!(finished(&env.harness, tree.inner).await, "aborted");
    env.close().await;
}

#[tokio::test]
async fn aborts_a_conversation_queued_inputs_withdrawn_writes_kept_foreground_work_aborted_background_kept(
) {
    let env = Env::new().await;
    let foreground = owned_child(&env, &env.root, "foreground", ChildOptions::default()).await;
    let background = owned_child(
        &env,
        &env.root,
        "background",
        ChildOptions {
            background: true,
            ..Default::default()
        },
    )
    .await;
    busy(&env.root, foreground.owner).await;
    let input = env
        .root
        .submit(SubmissionDraft::input("later"), ctx())
        .await
        .unwrap()
        .id;
    let write = env.root.submit(queued_note("w"), ctx()).await.unwrap().id;
    env.root.abort(ctx(), Default::default()).await.unwrap();
    for id in [foreground.owner, foreground.inner] {
        assert_eq!(status(&env.harness, id).await, TaskStatus::Terminal);
    }
    assert_ne!(
        status(&env.harness, background.owner).await,
        TaskStatus::Terminal
    );
    assert_ne!(
        status(&env.harness, background.inner).await,
        TaskStatus::Terminal
    );
    assert_eq!(
        submission_record(&env.harness, input)
            .await
            .reason
            .as_deref(),
        Some("aborted")
    );
    assert_eq!(
        submission_record(&env.harness, write).await.status,
        SubmissionStatus::Queued
    );
    env.harness
        .abort_task(background.owner, ctx())
        .await
        .unwrap();
    env.close().await;
}

#[tokio::test]
async fn aborts_work_created_below_a_held_failed_owner_but_not_below_a_terminal_one() {
    let env = Env::new().await;
    let tree = owned_child(
        &env,
        &env.root,
        "owner",
        ChildOptions {
            slow_inner: true,
            ..Default::default()
        },
    )
    .await;
    env.fx.open("owner", Ending::Failed);
    wait_abort_marked(&env.harness, tree.inner).await;
    assert_eq!(
        status(&env.harness, tree.owner).await,
        TaskStatus::Completing
    );
    let child = env
        .harness
        .conversation(tree.child, ctx())
        .await
        .unwrap()
        .unwrap();
    let during = create_hold(&env, &child, "during", false).await;
    assert_eq!(finished(&env.harness, during).await, "aborted");
    env.fx.done("abort.owner.inner");
    assert_eq!(finished(&env.harness, tree.owner).await, "failed");
    // A terminal owner never cascades: interrogating its conversation runs normally.
    let after = create_hold(&env, &child, "after", false).await;
    env.fx.done("after");
    assert_eq!(finished(&env.harness, after).await, "completed");
    env.close().await;
}

#[tokio::test]
async fn withdraws_queued_inputs_below_the_aborted_task_but_keeps_its_own_conversations_queue_and_queued_writes(
) {
    let env = Env::new().await;
    let tree = owned_child(&env, &env.root, "owner", ChildOptions::default()).await;
    let child = env
        .harness
        .conversation(tree.child, ctx())
        .await
        .unwrap()
        .unwrap();
    busy(&env.root, tree.owner).await;
    busy(&child, tree.inner).await;
    let own = env
        .root
        .submit(SubmissionDraft::input("own"), ctx())
        .await
        .unwrap()
        .id;
    let below = child
        .submit(SubmissionDraft::input("below"), ctx())
        .await
        .unwrap()
        .id;
    let write = child.submit(queued_note("w"), ctx()).await.unwrap().id;
    env.harness.abort_task(tree.owner, ctx()).await.unwrap();
    env.harness.wait_for_task(tree.inner, ctx()).await.unwrap();
    assert_eq!(
        submission_record(&env.harness, own).await.status,
        SubmissionStatus::Queued
    );
    assert_eq!(
        submission_record(&env.harness, below).await.status,
        SubmissionStatus::Unanswered
    );
    assert_eq!(
        submission_record(&env.harness, write).await.status,
        SubmissionStatus::Queued
    );
    env.close().await;
}

#[tokio::test]
async fn keeps_a_nested_background_owners_subtree_when_its_cancelled_background_owner_is_aborted() {
    let env = Env::new().await;
    let outer = owned_child(
        &env,
        &env.root,
        "outer",
        ChildOptions {
            background: true,
            ..Default::default()
        },
    )
    .await;
    let outer_child = env
        .harness
        .conversation(outer.child, ctx())
        .await
        .unwrap()
        .unwrap();
    let inner = owned_child(
        &env,
        &outer_child,
        "inner",
        ChildOptions {
            background: true,
            ..Default::default()
        },
    )
    .await;
    env.harness.abort_task(outer.owner, ctx()).await.unwrap();
    assert_eq!(finished(&env.harness, outer.inner).await, "aborted");
    assert_ne!(
        status(&env.harness, inner.owner).await,
        TaskStatus::Terminal
    );
    assert_ne!(
        status(&env.harness, inner.inner).await,
        TaskStatus::Terminal
    );
    env.harness.abort_task(inner.owner, ctx()).await.unwrap();
    env.close().await;
}

#[tokio::test]
async fn decides_idle_after_reopen_from_owner_edges_it_has_to_load_first() {
    let storage = memory();
    let env = Env::on(storage.clone()).await;
    let foreground = owned_child(&env, &env.root, "fg", ChildOptions::default()).await;
    let fg_child = env
        .harness
        .conversation(foreground.child, ctx())
        .await
        .unwrap()
        .unwrap();
    let deeper = owned_child(&env, &fg_child, "fg2", ChildOptions::default()).await;
    let background = owned_child(
        &env,
        &env.root,
        "bg",
        ChildOptions {
            background: true,
            ..Default::default()
        },
    )
    .await;
    env.fx.done("fg");
    env.fx.done("fg2");
    // Both owners hold their outcomes while the work below them runs.
    wait_status(&env.harness, foreground.owner, TaskStatus::Completing).await;
    wait_status(&env.harness, deeper.owner, TaskStatus::Completing).await;
    env.close().await;

    storage.reopen();
    let env = env.reopened(storage.clone()).await;
    // Two levels below completed foreground owners, the inner tasks keep the root busy.
    let (root, harness) = (env.root.clone(), env.harness.clone());
    let idle = spawn(async move { root.wait_for_idle(ctx()).await });
    let harness_idle = spawn(async move { harness.wait_for_idle(ctx()).await });
    assert!(!settled(&idle).await);
    assert!(!settled(&harness_idle).await);
    env.fx.done("fg.inner");
    env.fx.done("fg2.inner");
    // The background subtree does not count.
    join(idle).await.unwrap();
    join(harness_idle).await.unwrap();
    assert_eq!(
        status(&env.harness, foreground.owner).await,
        TaskStatus::Terminal
    );
    assert_ne!(
        status(&env.harness, background.inner).await,
        TaskStatus::Terminal
    );
    env.harness
        .abort_task(background.owner, ctx())
        .await
        .unwrap();
    env.close().await;
}

async fn derives_marks_a_crash_left_unapplied(abort_requested: bool) {
    let storage = memory();
    // Without a Harness, nothing derives marks: a cancelled owner with a live task below it.
    let fx = Fx::new();
    let hold = hold_task(&fx);
    let session = create_session(storage.clone(), SessionOptions::default());
    let tree = {
        let hold = hold.clone();
        session
            .commit(
                move |tx| async move {
                    let root = tx
                        .create_conversation(ConversationOwnership::Ownerless)
                        .await?;
                    let mut options = TaskOptions::new(TaskOwnership::Conversation);
                    options.conversation_id = Some(root.id);
                    let owner = tx
                        .create_task(&hold, json!({"name": "gone"}), options)
                        .await?;
                    let child = tx
                        .create_conversation(ConversationOwnership::Task(owner))
                        .await?;
                    let mut inner_options = TaskOptions::new(TaskOwnership::Conversation);
                    inner_options.conversation_id = Some(child.id);
                    let inner = tx
                        .create_task(&hold, json!({"name": "orphan"}), inner_options)
                        .await?;
                    Ok((owner, inner))
                },
                ctx(),
            )
            .await
            .unwrap()
    };
    let (owner, inner) = tree;
    session
        .commit(
            move |tx| async move {
                let found = tx.task(owner).await?.expect("owner");
                let state = if abort_requested {
                    TaskState::Pending {
                        checkpoint: json!({"phase": "hold"}),
                    }
                } else {
                    TaskState::Completing {
                        outcome: TaskOutcome::Failed {
                            error: TaskOutcomeError {
                                message: "crash".into(),
                                detail: None,
                            },
                            result: None,
                        },
                    }
                };
                let mut next = set_state(&found, state);
                next.abort_requested = abort_requested;
                tx.set_task(next)
            },
            ctx(),
        )
        .await
        .unwrap();
    session.close(ctx()).await.unwrap();

    storage.reopen();
    let setup = setup();
    install(&setup.registry, Extension::new("tasks").with_task(hold));
    let harness = open(storage, &setup).await;
    harness.resume().unwrap();
    assert_eq!(finished(&harness, inner).await, "aborted");
    // The owner finishes only after the work below it.
    let expected = if abort_requested { "aborted" } else { "failed" };
    assert_eq!(finished(&harness, owner).await, expected);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn derives_marks_a_crash_left_unapplied_below_a_held_failed_owner_at_open() {
    derives_marks_a_crash_left_unapplied(false).await;
}

#[tokio::test]
async fn derives_marks_a_crash_left_unapplied_below_an_abort_marked_owner_at_open() {
    derives_marks_a_crash_left_unapplied(true).await;
}

#[tokio::test]
async fn withdraws_an_input_queued_below_a_held_failed_owner_after_its_cascade() {
    let env = Env::new().await;
    let tree = owned_child(
        &env,
        &env.root,
        "owner",
        ChildOptions {
            slow_inner: true,
            ..Default::default()
        },
    )
    .await;
    let child = env
        .harness
        .conversation(tree.child, ctx())
        .await
        .unwrap()
        .unwrap();
    // The inner task stands in for the child's run, which stays busy after the cascade.
    busy(&child, tree.inner).await;
    env.fx.open("owner", Ending::Failed);
    wait_abort_marked(&env.harness, tree.inner).await;
    let late = child
        .submit(SubmissionDraft::input("late"), ctx())
        .await
        .unwrap();
    let settled = late.wait(ctx()).await.unwrap();
    assert_eq!(settled.status, SubmissionStatus::Unanswered);
    assert_eq!(settled.reason.as_deref(), Some("aborted"));
    env.fx.done("abort.owner.inner");
    env.harness.wait_for_task(tree.owner, ctx()).await.unwrap();
    env.close().await;
}

#[tokio::test]
async fn marks_work_admitted_after_reopen_below_a_cancelled_owner_whose_edge_was_not_loaded() {
    let storage = memory();
    let env = Env::on(storage.clone()).await;
    let tree = owned_child(
        &env,
        &env.root,
        "owner",
        ChildOptions {
            slow_owner: true,
            ..Default::default()
        },
    )
    .await;
    env.fx.done("owner.inner");
    env.harness.wait_for_task(tree.inner, ctx()).await.unwrap();
    // The owner stays live and cancelled in its slow abort handler.
    env.harness.abort_task(tree.owner, ctx()).await.unwrap();
    env.close().await;

    // The child is empty at open, so nothing loads its edge until new work arrives.
    storage.reopen();
    let env = env.reopened(storage.clone()).await;
    let child = env
        .harness
        .conversation(tree.child, ctx())
        .await
        .unwrap()
        .unwrap();
    let late = create_hold(&env, &child, "late", false).await;
    assert_eq!(finished(&env.harness, late).await, "aborted");
    env.fx.done("abort.owner");
    assert_eq!(finished(&env.harness, tree.owner).await, "aborted");
    env.close().await;
}

#[tokio::test]
async fn cascades_from_an_owner_the_scheduler_orphans() {
    let env = Env::new().await;
    let unregistered = unregistered_task();
    let hold = env.tasks.hold.clone();
    let (owner, inner) = env
        .root
        .commit(
            move |tx| async move {
                let owner = tx
                    .create_task(
                        &unregistered,
                        json!({"name": "unregistered"}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await?;
                let child = tx
                    .create_conversation(ConversationOwnership::Task(owner))
                    .await?;
                let mut options = TaskOptions::new(TaskOwnership::Conversation);
                options.conversation_id = Some(child.id);
                let inner = tx
                    .create_task(&hold, json!({"name": "below"}), options)
                    .await?;
                Ok((owner, inner))
            },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(
        env.harness.abort_task(owner, ctx()).await.unwrap(),
        AbortTaskResult::Marked
    );
    let settled = env.harness.wait_for_task(owner, ctx()).await.unwrap();
    assert_eq!(
        outcome_of(&settled),
        TaskOutcome::Orphaned {
            reason: "missing_task".into()
        }
    );
    assert_eq!(finished(&env.harness, inner).await, "aborted");
    env.close().await;
}

#[tokio::test]
async fn cancels_only_the_callers_wait_never_the_shared_work() {
    let env = Env::new().await;
    let tree = owned_child(&env, &env.root, "owner", ChildOptions::default()).await;
    let (waiting, cancel) = with_cancel(ctx());
    let root = env.root.clone();
    let idle = spawn(async move { root.wait_for_idle(&waiting).await });
    cancel.cancel("stop waiting");
    expect_contains(join(idle).await, "stop waiting");
    assert_ne!(status(&env.harness, tree.inner).await, TaskStatus::Terminal);

    // Cancelling an abort after its commit leaves the marks in place.
    let slow = owned_child(&env, &env.root, "slow", ChildOptions::default()).await;
    let slow_owner = slow.owner;
    env.root
        .commit(
            move |tx| async move {
                let found = tx.task(slow_owner).await?.expect("slow owner");
                let mut next = found.clone();
                next.input = json!({"name": "slow", "slowAbort": true});
                tx.set_task(next)
            },
            ctx(),
        )
        .await
        .unwrap();
    let (aborting, cancel_abort) = with_cancel(ctx());
    let root = env.root.clone();
    let abort = spawn(async move { root.abort(&aborting, Default::default()).await });
    wait_abort_marked(&env.harness, slow.owner).await;
    cancel_abort.cancel("stop aborting");
    expect_contains(join(abort).await, "stop aborting");
    env.fx.done("abort.slow");
    for id in [tree.owner, tree.inner, slow.owner, slow.inner] {
        assert_eq!(finished(&env.harness, id).await, "aborted");
    }
    env.close().await;
}

#[tokio::test]
async fn aborts_a_waiting_child_whose_awaited_task_completes_in_the_commit_that_marks_its_owner() {
    let env = Env::new().await;
    let (hold, waiter) = (env.tasks.hold.clone(), env.tasks.waiter.clone());
    let (owner, dependency, blocked) = env
        .root
        .commit(
            move |tx| async move {
                let owner = tx
                    .create_task(
                        &hold,
                        json!({"name": "owner"}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await?;
                let child = tx
                    .create_conversation(ConversationOwnership::Task(owner))
                    .await?;
                let dependency = tx
                    .create_task(
                        &hold,
                        json!({"name": "dependency"}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await?;
                let mut options = TaskOptions::new(TaskOwnership::Conversation);
                options.conversation_id = Some(child.id);
                let blocked = tx
                    .create_task(&waiter, json!({"on": [dependency]}), options)
                    .await?;
                Ok((owner, dependency, blocked))
            },
            ctx(),
        )
        .await
        .unwrap();
    {
        let fx = env.fx.clone();
        wait_for(|| {
            let fx = fx.clone();
            async move { fx.runs.get("dependency") == 1 && fx.runs.get("owner") == 1 }
        })
        .await;
    }
    wait_status(&env.harness, blocked, TaskStatus::Waiting).await;
    // One commit completes the dependency and marks the owner.
    env.root
        .commit(
            move |tx| async move {
                let completed_dependency = tx.task(dependency).await?.expect("dependency");
                let marked = tx.task(owner).await?.expect("owner");
                tx.set_task(set_state(
                    &completed_dependency,
                    TaskState::Terminal {
                        outcome: TaskOutcome::Completed {
                            result: Value::Null,
                        },
                    },
                ))?;
                tx.set_task(with_abort(marked, true, None))
            },
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(finished(&env.harness, blocked).await, "aborted");
    env.close().await;
}

/// A storage that rejects the commit that abort-marks the task set in `target`, once.
struct RejectMark {
    target: Mutex<Option<TaskId>>,
}

#[async_trait::async_trait]
impl Hooks for RejectMark {
    async fn commit(&self, writes: &[StorageWrite]) -> pi_durable::Result<()> {
        let target = *self.target.lock();
        let marks = writes.iter().any(|write| match write {
            StorageWrite::Task { value } => Some(value.id) == target && value.abort_requested,
            _ => false,
        });
        if marks {
            *self.target.lock() = None;
            return Err(Error::msg("disk gone"));
        }
        Ok(())
    }
}

async fn session_failure(harness: &Harness) -> String {
    match harness.session().closed().await {
        SessionEnd::Failed(error) => error.to_string(),
        SessionEnd::Closed => panic!("the session closed without failing"),
    }
}

#[tokio::test]
async fn applies_marks_found_through_an_edge_loaded_after_reopen_once_a_failed_cascade_commit_is_reopened(
) {
    let hooks = Arc::new(RejectMark {
        target: Mutex::new(None),
    });
    let storage = HookStorage::new(hooks.clone());
    let env = Env::on(storage.clone()).await;
    let tree = owned_child(
        &env,
        &env.root,
        "owner",
        ChildOptions {
            slow_owner: true,
            ..Default::default()
        },
    )
    .await;
    env.fx.done("owner.inner");
    env.harness.wait_for_task(tree.inner, ctx()).await.unwrap();
    env.harness.abort_task(tree.owner, ctx()).await.unwrap();
    env.close().await;

    storage.inner.reopen();
    let env = env.reopened(storage.clone()).await;
    let child = env
        .harness
        .conversation(tree.child, ctx())
        .await
        .unwrap()
        .unwrap();
    let hold = env.tasks.hold.clone();
    let target = hooks.clone();
    let late = child
        .commit(
            move |tx| async move {
                let id = tx
                    .create_task(
                        &hold,
                        json!({"name": "late"}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await?;
                *target.target.lock() = Some(id);
                Ok(id)
            },
            ctx(),
        )
        .await
        .unwrap();
    // The failed cascade commit fails the Harness. The owner's abort handler may return now.
    env.fx.done("abort.owner");
    assert_eq!(session_failure(&env.harness).await, "disk gone");
    env.close().await;
    // Reopening derives the mark again.
    storage.inner.reopen();
    let env = env.reopened(storage.clone()).await;
    assert_eq!(finished(&env.harness, late).await, "aborted");
    env.close().await;
}

#[tokio::test]
async fn fails_the_harness_on_a_failed_cascade_commit_and_reopening_applies_the_cascade() {
    let hooks = Arc::new(RejectMark {
        target: Mutex::new(None),
    });
    let storage = HookStorage::new(hooks.clone());
    let env = Env::on(storage.clone()).await;
    let tree = owned_child(&env, &env.root, "owner", ChildOptions::default()).await;
    *hooks.target.lock() = Some(tree.inner);
    env.fx.open("owner", Ending::Failed);
    assert_eq!(session_failure(&env.harness).await, "disk gone");
    assert_eq!(*env.setup.reports.lock(), ["disk gone".to_owned()]);
    env.close().await;
    storage.inner.reopen();
    let env = env.reopened(storage.clone()).await;
    assert_eq!(finished(&env.harness, tree.inner).await, "aborted");
    env.close().await;
}

// ─── owned conversations from tools and supervisors ──────────────────────────────────────────────────────────

fn faux_child(tx_id: ConversationId) -> (ConversationId, AgentChange) {
    (
        tx_id,
        AgentChange {
            model: Change::Set(ModelRef::new("faux", "faux")),
            ..Default::default()
        },
    )
}

/// Create a conversation owned by the tool call `task_id`, with the faux model.
async fn tool_child(
    api: &pi_durable::harness::ToolExecutionApi,
    context: &pi_chord::context::Context,
) -> pi_durable::Result<ConversationId> {
    let task_id = api.task_id;
    api.commit(
        move |tx| async move {
            let created = tx
                .create_conversation(ConversationOwnership::Task(task_id))
                .await?;
            let (id, change) = faux_child(created.id);
            configure(&tx, id, &change).await?;
            Ok(created.id)
        },
        context,
    )
    .await
}

fn delegate_schema() -> Value {
    json!({"type": "object", "properties": {}})
}

#[tokio::test]
async fn gives_a_tool_an_invocation_bound_handle_whose_submissions_stay_durable_after_the_call_ends(
) {
    let setup = setup();
    let handle_slot: Arc<Mutex<Option<ConversationHandle>>> = Arc::new(Mutex::new(None));
    let submission_slot: Arc<Mutex<Option<BoundSubmission>>> = Arc::new(Mutex::new(None));
    let missing_was_none = Arc::new(AtomicBool::new(false));
    let tool = {
        let (handle_slot, submission_slot, missing_was_none) = (
            handle_slot.clone(),
            submission_slot.clone(),
            missing_was_none.clone(),
        );
        ToolRegistration::new(
            "delegate",
            "Delegates",
            delegate_schema(),
            move |_args, api, context| {
                let (handle_slot, submission_slot, missing_was_none) = (
                    handle_slot.clone(),
                    submission_slot.clone(),
                    missing_was_none.clone(),
                );
                async move {
                    let child = tool_child(&api, &context).await?;
                    missing_was_none.store(
                        api.runtime()
                            .conversation(ConversationId(99_999), &context)
                            .await?
                            .is_none(),
                        Ordering::SeqCst,
                    );
                    let handle = api
                        .runtime()
                        .conversation(child, &context)
                        .await?
                        .expect("child exists");
                    let submission = handle
                        .submit(
                            SubmissionDraft::input("child task").with_request_id("child"),
                            &context,
                        )
                        .await?;
                    let settled = submission.wait(&context).await?;
                    *handle_slot.lock() = Some(handle);
                    *submission_slot.lock() = Some(submission);
                    Ok(ToolExecutionResult::text(format!("{:?}", settled.status)))
                }
            },
        )
    };
    install(&setup.registry, Extension::new("tools").with_tool(tool));
    setup.faux.respond([
        assistant_calls("calling", &[("c1", "delegate", json!({}))]),
        assistant("child answer"),
        assistant("done"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert!(missing_was_none.load(Ordering::SeqCst));
    let handle = handle_slot.lock().clone().expect("handle");
    let submission = submission_slot.lock().clone().expect("submission");
    // The call ended: the handle and its submission reject, while the submission record remains.
    expect_contains(
        handle.submit(SubmissionDraft::input("again"), ctx()).await,
        "invocation has ended",
    );
    expect_contains(handle.wait_for_idle(ctx()).await, "invocation has ended");
    expect_contains(
        handle.abort(ctx(), Default::default()).await,
        "invocation has ended",
    );
    expect_contains(submission.wait(ctx()).await, "invocation has ended");
    // Nothing was admitted or marked after the call ended.
    let child = harness
        .conversation(handle.id, ctx())
        .await
        .unwrap()
        .unwrap();
    let entries = harness_support::all_entries(&child).await;
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.kind == "pi.user")
            .count(),
        1
    );
    let inspection = harness.inspect(ctx()).await.unwrap();
    assert!(inspection
        .tasks
        .iter()
        .all(|task| task.record.conversation_id != handle.id));
    assert_eq!(
        submission_record(&harness, submission.id).await.status,
        SubmissionStatus::Done
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn rejects_a_handle_operation_queued_on_the_line_when_the_invocation_ends_before_it_runs() {
    let setup = setup();
    let ready: Arc<Mutex<Option<(ConversationId, TaskId)>>> = Arc::new(Mutex::new(None));
    let go: Gates<()> = Gates::new();
    let submitting: Arc<
        Mutex<
            Option<
                tokio::task::JoinHandle<pi_durable::Result<pi_durable::harness::BoundSubmission>>,
            >,
        >,
    > = Arc::new(Mutex::new(None));
    let tool = {
        let (ready, go, submitting) = (ready.clone(), go.clone(), submitting.clone());
        ToolRegistration::new(
            "delegate",
            "Delegates late",
            delegate_schema(),
            move |_args, api, context| {
                let (ready, go, submitting) = (ready.clone(), go.clone(), submitting.clone());
                async move {
                    let task_id = api.task_id;
                    let child = api
                        .commit(
                            move |tx| async move {
                                Ok(tx
                                    .create_conversation(ConversationOwnership::Task(task_id))
                                    .await?
                                    .id)
                            },
                            &context,
                        )
                        .await?;
                    let handle = api
                        .runtime()
                        .conversation(child, &context)
                        .await?
                        .expect("child exists");
                    *ready.lock() = Some((child, task_id));
                    go.wait("go").await;
                    // Called while the invocation is alive, with a context that is not the call's: the handle binds it to the
                    // invocation. It reaches the line only after the abort mark.
                    let late = tokio::spawn(async move {
                        handle.submit(SubmissionDraft::input("late"), ctx()).await
                    });
                    *submitting.lock() = Some(late);
                    api.runtime().signal().wait().await;
                    Err(Error::msg("aborted"))
                }
            },
        )
    };
    install(&setup.registry, Extension::new("tools").with_tool(tool));
    setup
        .faux
        .respond([assistant_calls("calling", &[("c1", "delegate", json!({}))])]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    let (child, task_id) = wait_value_of(&ready).await;
    // Hold the Session line, queue the abort mark behind it, then let the tool queue its submit.
    let release: Gates<()> = Gates::new();
    let holding = {
        let (root, release) = (root.clone(), release.clone());
        spawn(async move {
            root.commit(
                move |_tx| async move {
                    release.wait("release").await;
                    Ok(())
                },
                ctx(),
            )
            .await
        })
    };
    support::flush().await;
    let aborting = {
        let harness = harness.clone();
        spawn(async move { harness.abort_task(task_id, ctx()).await })
    };
    support::flush().await;
    go.open("go", ());
    let late = wait_value_of_option(&submitting).await;
    support::flush().await;
    release.open("release", ());
    join(holding).await.unwrap();
    join(aborting).await.unwrap();
    assert!(join(late).await.is_err());
    let child_conversation = harness.conversation(child, ctx()).await.unwrap().unwrap();
    assert!(harness_support::all_entries(&child_conversation)
        .await
        .is_empty());
    let inspection = harness.inspect(ctx()).await.unwrap();
    assert!(inspection
        .submissions
        .iter()
        .all(|record| record.conversation_id != child));
    harness.close(ctx()).await.unwrap();
}

async fn wait_value_of<T: Clone + Send + 'static>(slot: &Arc<Mutex<Option<T>>>) -> T {
    let slot = slot.clone();
    harness_support::wait_value(|| {
        let slot = slot.clone();
        async move { slot.lock().clone() }
    })
    .await
}

async fn wait_value_of_option<T: Send + 'static>(slot: &Arc<Mutex<Option<T>>>) -> T {
    let slot = slot.clone();
    harness_support::wait_value(|| {
        let slot = slot.clone();
        async move { slot.lock().take() }
    })
    .await
}

#[tokio::test]
async fn aborts_a_subagent_run_with_its_parents_conversation_rejecting_the_waiting_tool() {
    let setup = setup();
    let child_slot: Arc<Mutex<Option<ConversationId>>> = Arc::new(Mutex::new(None));
    let tool_wait: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let tool = {
        let (child_slot, tool_wait) = (child_slot.clone(), tool_wait.clone());
        ToolRegistration::new(
            "delegate",
            "Delegates",
            delegate_schema(),
            move |_args, api, context| {
                let (child_slot, tool_wait) = (child_slot.clone(), tool_wait.clone());
                async move {
                    let child = tool_child(&api, &context).await?;
                    *child_slot.lock() = Some(child);
                    let handle = api
                        .runtime()
                        .conversation(child, &context)
                        .await?
                        .expect("child exists");
                    let submission = handle
                        .submit(SubmissionDraft::input("child task"), &context)
                        .await?;
                    match submission.wait(&context).await {
                        Ok(settled) => {
                            Ok(ToolExecutionResult::text(format!("{:?}", settled.status)))
                        }
                        Err(error) => {
                            *tool_wait.lock() = Some(error.to_string());
                            Err(error)
                        }
                    }
                }
            },
        )
    };
    install(&setup.registry, Extension::new("tools").with_tool(tool));
    let reached = Arc::new(tokio::sync::Notify::new());
    setup.faux.push(Step::Message(assistant_calls(
        "calling",
        &[("c1", "delegate", json!({}))],
    )));
    setup.faux.push(Step::Hang(reached.clone()));
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let input = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    reached.notified().await;
    root.abort(ctx(), Default::default()).await.unwrap();
    let settled = input.wait(ctx()).await.unwrap();
    assert_eq!(settled.status, SubmissionStatus::Unanswered);
    assert_eq!(settled.reason.as_deref(), Some("aborted"));
    let message = wait_value_of(&tool_wait).await;
    assert!(!message.is_empty());
    let child = child_slot.lock().expect("child");
    let child_conversation = harness.conversation(child, ctx()).await.unwrap().unwrap();
    child_conversation.wait_for_idle(ctx()).await.unwrap();
    let live: Option<LiveState> = harness
        .session()
        .snapshot_as(live_doc(), child, ctx())
        .await
        .unwrap();
    assert_eq!(live.unwrap_or_default(), LiveState::default());
    let inspection = harness.inspect(ctx()).await.unwrap();
    assert!(inspection
        .submissions
        .iter()
        .all(|record| record.conversation_id != child));
    harness.wait_for_idle(ctx()).await.unwrap();
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn lets_a_running_tool_abort_its_owned_child_and_continue() {
    let setup = setup();
    let reached = Arc::new(tokio::sync::Notify::new());
    let tool = {
        let reached = reached.clone();
        ToolRegistration::new(
            "delegate",
            "Delegates and cancels",
            delegate_schema(),
            move |_args, api, context| {
                let reached = reached.clone();
                async move {
                    let child = tool_child(&api, &context).await?;
                    let handle = api
                        .runtime()
                        .conversation(child, &context)
                        .await?
                        .expect("child exists");
                    let submission = handle
                        .submit(SubmissionDraft::input("child task"), &context)
                        .await?;
                    reached.notified().await;
                    handle.abort(&context, Default::default()).await?;
                    let settled = submission.wait(&context).await?;
                    Ok(ToolExecutionResult::text(format!(
                        "child {:?}",
                        settled.status
                    )))
                }
            },
        )
    };
    install(&setup.registry, Extension::new("tools").with_tool(tool));
    let child_reached = reached.clone();
    setup.faux.push(Step::Message(assistant_calls(
        "calling",
        &[("c1", "delegate", json!({}))],
    )));
    setup.faux.push(Step::Hang(child_reached));
    setup.faux.respond([assistant("done")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let settled = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn aborts_the_children_of_a_tool_call_that_throws_or_is_interrupted_while_the_run_continues()
{
    let setup = setup();
    let storage = memory();
    let children: Arc<Mutex<Vec<TaskId>>> = Arc::new(Mutex::new(Vec::new()));
    let running = Arc::new(tokio::sync::Notify::new());
    let hold = hold_task(&Fx::new());
    install(
        &setup.registry,
        Extension::new("hold").with_task(hold.clone()),
    );
    let tool = {
        let (children, running, hold) = (children.clone(), running.clone(), hold.clone());
        ToolRegistration::new(
            "spawn",
            "Starts owned work, then throws or hangs",
            json!({"type": "object", "properties": {"mode": {"type": "string"}}, "required": ["mode"]}),
            move |args, api, context| {
                let (children, running, hold) = (children.clone(), running.clone(), hold.clone());
                async move {
                    let task_id = api.task_id;
                    let call_id = api.call_id.clone();
                    let child = api
                        .commit(
                            move |tx| async move {
                                let created = tx
                                    .create_conversation(ConversationOwnership::Task(task_id))
                                    .await?;
                                let mut options = TaskOptions::new(TaskOwnership::Conversation);
                                options.conversation_id = Some(created.id);
                                tx.create_task(
                                    &hold,
                                    json!({"name": format!("child.{call_id}")}),
                                    options,
                                )
                                .await
                            },
                            &context,
                        )
                        .await?;
                    children.lock().push(child);
                    if args["mode"] == "throw" {
                        return Err(Error::msg("spawn failed"));
                    }
                    running.notify_one();
                    api.runtime().signal().wait().await;
                    Err(Error::msg("aborted"))
                }
            },
        )
    };
    install(&setup.registry, Extension::new("tools").with_tool(tool));
    let call =
        |mode: &str, id: &str| assistant_calls("calling", &[(id, "spawn", json!({"mode": mode}))]);
    setup.faux.respond([
        call("throw", "c1"),
        assistant("after throw"),
        call("hang", "c2"),
    ]);
    let (harness, root) = open_chat(storage.clone(), &setup).await;
    harness.resume().unwrap();
    let first = root
        .submit(SubmissionDraft::input("one"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(first.status, SubmissionStatus::Done);
    let first_child = children.lock()[0];
    assert_eq!(finished(&harness, first_child).await, "aborted");

    // The second call hangs until the process stops; on reopen it is interrupted.
    let second = root
        .submit(SubmissionDraft::input("two"), ctx())
        .await
        .unwrap()
        .id;
    running.notified().await;
    harness.close(ctx()).await.unwrap();
    setup.faux.respond([assistant("after interrupt")]);
    storage.reopen();
    let (harness, _root) = open_chat(storage.clone(), &setup).await;
    harness.resume().unwrap();
    let second_child = children.lock()[1];
    assert_eq!(finished(&harness, second_child).await, "aborted");
    let settled = harness
        .submission(second, ctx())
        .await
        .unwrap()
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    let tools = harness
        .commit(
            |tx| async move {
                let query = pi_durable::types::TaskQuery {
                    kind: Some("pi.tool".into()),
                    ..Default::default()
                };
                tx.scan_tasks(&query, 10, None).await
            },
            ctx(),
        )
        .await
        .unwrap();
    let statuses: Vec<&str> = tools.items.iter().map(outcome_status).collect();
    assert_eq!(statuses, ["failed", "failed"]);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reruns_a_replay_safe_subagent_tool_after_a_restart_with_the_same_child_and_submission() {
    let setup = setup();
    let storage = memory();
    let children: Arc<Mutex<Vec<ConversationId>>> = Arc::new(Mutex::new(Vec::new()));
    let mut tool = {
        let children = children.clone();
        ToolRegistration::new(
            "subagent",
            "Delegates",
            delegate_schema(),
            move |_args, api, context| {
                let children = children.clone();
                async move {
                    let task_id = api.task_id;
                    let child = api
                        .commit(
                            move |tx| async move {
                                let query = ConversationQuery {
                                    owner_task_id: Some(task_id),
                                    ..Default::default()
                                };
                                if let Some(existing) =
                                    tx.scan_conversations(&query, 1, None).await?.items.first()
                                {
                                    return Ok(existing.id);
                                }
                                let created = tx
                                    .create_conversation(ConversationOwnership::Task(task_id))
                                    .await?;
                                let (id, change) = faux_child(created.id);
                                configure(&tx, id, &change).await?;
                                Ok(created.id)
                            },
                            &context,
                        )
                        .await?;
                    children.lock().push(child);
                    let request = SubmissionDraft::input("child task")
                        .with_request_id(format!("subagent:{task_id}"));
                    let handle = api
                        .runtime()
                        .conversation(child, &context)
                        .await?
                        .expect("child exists");
                    let settled = handle
                        .submit(request, &context)
                        .await?
                        .wait(&context)
                        .await?;
                    Ok(ToolExecutionResult::text(format!("{:?}", settled.status)))
                }
            },
        )
    };
    tool.replay = Some(Replay::Safe);
    install(&setup.registry, Extension::new("tools").with_tool(tool));
    let reached = Arc::new(tokio::sync::Notify::new());
    setup.faux.push(Step::Message(assistant_calls(
        "calling",
        &[("c1", "subagent", json!({}))],
    )));
    setup.faux.push(Step::Hang(reached.clone()));
    let (harness, root) = open_chat(storage.clone(), &setup).await;
    harness.resume().unwrap();
    let input = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    reached.notified().await;
    harness.close(ctx()).await.unwrap();

    setup
        .faux
        .respond([assistant("child answer"), assistant("done")]);
    storage.reopen();
    let (harness, root) = open_chat(storage.clone(), &setup).await;
    harness.resume().unwrap();
    let settled = harness
        .submission(input, ctx())
        .await
        .unwrap()
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    let ids = children.lock().clone();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[1], ids[0]);
    let child = harness.conversation(ids[0], ctx()).await.unwrap().unwrap();
    let entries = harness_support::all_entries(&child).await;
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.kind == "pi.user")
            .count(),
        1
    );
    let results: Vec<Value> = root
        .context(ctx(), None)
        .await
        .unwrap()
        .messages
        .into_iter()
        .filter(|message| message["role"] == "toolResult")
        .collect();
    assert_eq!(
        results
            .iter()
            .map(|message| message["isError"].clone())
            .collect::<Vec<_>>(),
        [json!(false)]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn lets_a_background_supervisor_resubmit_after_a_restart_without_submitting_twice() {
    use pi_durable::documents::define_doc;
    use pi_durable::types::{DocumentSemantics, ForkPolicy, HistoryPolicy, JsonObject};
    let setup = setup();
    let storage = memory();
    let children = Arc::new(
        define_doc(
            "test.children",
            1,
            DocumentSemantics::Conversation {
                history: HistoryPolicy::Latest,
                fork: ForkPolicy::Initial,
            },
            JsonObject::new,
        )
        .build()
        .unwrap(),
    );
    let supervisor_task = {
        let children = children.clone();
        define_task(
            "test.supervisor",
            1,
            |_| Ok(json!({"phase": "run"})),
            |_task, runtime, context| async move { runtime.commit(|_, _| async { Ok(Some(aborted_next(None))) }, &context).await },
        )
        .phase("run", move |task, runtime, context| {
            let children = children.clone();
            async move {
                let parent: ConversationId = serde_json::from_value(task.input["parent"].clone())?;
                let snapshot = runtime.snapshot(&children, parent, &context).await?.expect("children document");
                let id: ConversationId = serde_json::from_value(snapshot["child"].clone())?;
                let child = runtime.conversation(id, &context).await?.expect("child exists");
                let submission = child.submit(SubmissionDraft::input("work").with_request_id("stable"), &context).await?;
                let settled = submission.wait(&context).await?;
                if settled.status != SubmissionStatus::Done {
                    return Err(Error::msg(format!("{:?}", settled.status)));
                }
                let answer = settled.answer.expect("answer entry");
                runtime
                    .commit(move |_, _| async move { Ok(Some(completed_next(json!({"answer": answer})))) }, &context)
                    .await
            }
        })
        .build()
    };
    install(
        &setup.registry,
        Extension::new("supervisor").with_task(supervisor_task.clone()),
    );
    let first = Arc::new(tokio::sync::Notify::new());
    setup.faux.push(Step::Hang(first.clone()));
    setup.faux.respond([assistant("answer")]);
    let (harness, root) = open_chat(storage.clone(), &setup).await;
    let root_id = root.id;
    let doc = children.clone();
    let (supervisor, child) = root
        .commit(
            move |tx| async move {
                let mut options = TaskOptions::new(TaskOwnership::Conversation);
                options.background = Some(true);
                let supervisor = tx
                    .create_task(&supervisor_task, json!({"parent": root_id}), options)
                    .await?;
                let created = tx
                    .create_conversation(ConversationOwnership::Task(supervisor))
                    .await?;
                let (id, change) = faux_child(created.id);
                configure(&tx, id, &change).await?;
                let draft = tx.doc(&doc, root_id).await?;
                draft.set("child", json!(created.id))?;
                Ok((supervisor, created.id))
            },
            ctx(),
        )
        .await
        .unwrap();
    harness.resume().unwrap();
    // The submission is admitted and its generation requested; then the process stops.
    first.notified().await;
    harness.close(ctx()).await.unwrap();

    storage.reopen();
    let (harness, root) = open_chat(storage.clone(), &setup).await;
    harness.resume().unwrap();
    assert_eq!(finished(&harness, supervisor).await, "completed");
    let child_conversation = harness.conversation(child, ctx()).await.unwrap().unwrap();
    let entries = harness_support::all_entries(&child_conversation).await;
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.kind == "pi.user")
            .count(),
        1
    );
    // The root never waited for the background supervisor.
    root.wait_for_idle(ctx()).await.unwrap();
    harness.close(ctx()).await.unwrap();
}

#[allow(dead_code)]
fn unused(_: ControlledStorage, _: Setup, _: ChildOptions) {
    let _ = child_options;
    let _ = TaskAbortReason::Restart;
}
