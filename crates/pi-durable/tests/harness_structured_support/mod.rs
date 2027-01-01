//! Shared by `harness_structured` and `harness_structured_rounds`: the scriptable `test.node` task of
//! `harness-structured.test.ts` (per-name behaviors, named gates, a handler log) and Harness open helpers. Each test
//! owns its `Fx` (the TS file keeps module-level maps cleared in `afterEach`). The including file declares
//! `mod harness_boundary_support; mod harness_support; mod support; mod harness_structured_support;`.
#![allow(dead_code)]

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, OnceLock};

use futures::future::BoxFuture;
use futures::FutureExt;
use parking_lot::Mutex;
use pi_chord::context::Context;
use pi_durable::harness::task::checkpoint_of;
use pi_durable::harness::{
    define_task, Conversation, Extension, Harness, NextTaskState, Task, TaskRuntime,
};
use pi_durable::ids::TaskId;
use pi_durable::session::Tx;
use pi_durable::types::{
    JoinPolicy, Storage, TaskOptions, TaskOutcome, TaskOutcomeError, TaskOwnership, TaskRecord,
    TaskState, TaskStatus,
};
use pi_durable::{Error, Result};
use serde_json::json;

use crate::harness_boundary_support::*;
use crate::harness_support::*;

/// How a default run ends once its gate opens: its outcome, or a throw that faults it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Completed,
    Failed,
    Throw,
}

pub type RunFn = Arc<dyn Fn(TaskRuntime, Context) -> BoxFuture<'static, Result<()>> + Send + Sync>;
pub type ResumeFn =
    Arc<dyn Fn(TaskRuntime, Context, u64) -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// Per-name behavior of `Node`; unscripted parts use the defaults.
#[derive(Default, Clone)]
pub struct Behavior {
    pub run: Option<RunFn>,
    pub resume: Option<ResumeFn>,
    pub abort: Option<RunFn>,
}

#[derive(Clone)]
pub struct Fx {
    pub gates: Gates<Ending>,
    /// Handler starts and ends in order, such as `run:a`, `abort:a`.
    pub log: Arc<Mutex<Vec<String>>>,
    behaviors: Arc<Mutex<HashMap<String, Behavior>>>,
    node: Arc<OnceLock<Task>>,
}

impl Fx {
    pub fn new() -> Fx {
        let fx = Fx {
            gates: Gates::new(),
            log: Arc::new(Mutex::new(Vec::new())),
            behaviors: Arc::new(Mutex::new(HashMap::new())),
            node: Arc::new(OnceLock::new()),
        };
        fx.node.set(node_task(&fx)).ok();
        fx
    }

    pub fn node(&self) -> Task {
        self.node.get().expect("node").clone()
    }

    pub fn open(&self, name: &str) {
        self.gates.open(name, Ending::Completed);
    }

    pub fn open_with(&self, name: &str, ending: Ending) {
        self.gates.open(name, ending);
    }

    pub fn logged(&self, line: &str) -> bool {
        self.log.lock().iter().any(|entry| entry == line)
    }

    pub fn log_lines(&self) -> Vec<String> {
        self.log.lock().clone()
    }

    /// Log lines starting with `prefix`.
    pub fn log_with(&self, prefix: &str) -> Vec<String> {
        self.log
            .lock()
            .iter()
            .filter(|line| line.starts_with(prefix))
            .cloned()
            .collect()
    }

    fn behavior(&self, name: &str) -> Behavior {
        self.behaviors.lock().get(name).cloned().unwrap_or_default()
    }

    fn edit(&self, name: &str, change: impl FnOnce(&mut Behavior)) {
        change(self.behaviors.lock().entry(name.to_owned()).or_default());
    }

    pub fn script_run<F, Fut>(&self, name: &str, run: F)
    where
        F: Fn(TaskRuntime, Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.edit(name, |behavior| {
            behavior.run = Some(Arc::new(move |rt, ctx| run(rt, ctx).boxed()))
        });
    }

    pub fn script_resume<F, Fut>(&self, name: &str, resume: F)
    where
        F: Fn(TaskRuntime, Context, u64) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.edit(name, |behavior| {
            behavior.resume = Some(Arc::new(move |rt, ctx, round| {
                resume(rt, ctx, round).boxed()
            }))
        });
    }

    pub fn script_abort<F, Fut>(&self, name: &str, abort: F)
    where
        F: Fn(TaskRuntime, Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.edit(name, |behavior| {
            behavior.abort = Some(Arc::new(move |rt, ctx| abort(rt, ctx).boxed()))
        });
    }

    /// `name` waits for the gate `abort.<name>` in its abort handler, then ends aborted.
    pub fn slow_abort(&self, name: &str) {
        let fx = self.clone();
        let gate = format!("abort.{name}");
        self.script_abort(name, move |rt, ctx| {
            let fx = fx.clone();
            let gate = gate.clone();
            async move {
                fx.gates.wait(&gate).await;
                set(&rt, &ctx, aborted_next(None)).await
            }
        });
    }
}

pub fn name_of(task: &TaskRecord) -> String {
    task.input["name"].as_str().expect("task name").to_owned()
}

/// Commit `next` as the task's state.
pub async fn set(runtime: &TaskRuntime, context: &Context, next: NextTaskState) -> Result<()> {
    runtime
        .commit(move |_, _| async move { Ok(Some(next)) }, context)
        .await
}

pub fn end(ending: Ending, name: &str) -> NextTaskState {
    match ending {
        Ending::Completed => completed_next(json!(name)),
        _ => failed_next(&format!("{name} failed")),
    }
}

/// A terminal `aborted` state carrying the task name as its result.
pub fn aborted_with(name: &str) -> NextTaskState {
    NextTaskState::Terminal {
        outcome: TaskOutcome::Aborted {
            reason: None,
            result: Some(json!(name)),
        },
    }
}

/// Wait on `on`, resuming in round `round`.
pub fn wait_on(on: &[TaskId], policy: JoinPolicy, round: u64) -> NextTaskState {
    NextTaskState::Waiting {
        checkpoint: json!({"phase": "resume", "round": round}),
        on: on.to_vec(),
        policy,
    }
}

/// Keep running in the `resume` phase of round `round`.
pub fn resume_running(round: u64) -> NextTaskState {
    NextTaskState::Running {
        checkpoint: json!({"phase": "resume", "round": round}),
    }
}

pub fn own() -> TaskOptions {
    TaskOptions::new(TaskOwnership::Conversation)
}

pub fn owned(owner: TaskId) -> TaskOptions {
    TaskOptions::new(TaskOwnership::Task(owner))
}

pub fn own_in(conversation: pi_durable::ids::ConversationId) -> TaskOptions {
    TaskOptions {
        conversation_id: Some(conversation),
        ..own()
    }
}

pub fn background() -> TaskOptions {
    TaskOptions {
        background: Some(true),
        ..own()
    }
}

/// A child task named `name`, owned by `owner`.
pub async fn spawn_child(tx: &Tx, fx: &Fx, owner: TaskId, name: &str) -> Result<TaskId> {
    tx.create_task(&fx.node(), json!({"name": name}), owned(owner))
        .await
}

/// Create a `Node` named `name` in `tx`, owned as `options` says.
pub async fn create_node(tx: &Tx, fx: &Fx, name: &str, options: TaskOptions) -> Result<TaskId> {
    tx.create_task(&fx.node(), json!({"name": name}), options)
        .await
}

pub async fn start(
    conversation: &Conversation,
    fx: &Fx,
    name: &str,
    options: TaskOptions,
) -> TaskId {
    let node = fx.node();
    let name = name.to_owned();
    conversation
        .commit(
            move |tx| async move { tx.create_task(&node, json!({"name": name}), options).await },
            ctx(),
        )
        .await
        .unwrap()
}

/// A shared slot for an ID learned inside a handler.
pub type Slot = Arc<Mutex<Option<TaskId>>>;

pub fn slot() -> Slot {
    Arc::new(Mutex::new(None))
}

pub trait SlotExt {
    fn get(&self) -> TaskId;
    fn put(&self, id: TaskId);
    fn is_set(&self) -> bool;
}

impl SlotExt for Slot {
    fn get(&self) -> TaskId {
        self.lock().expect("slot set")
    }

    fn put(&self, id: TaskId) {
        *self.lock() = Some(id);
    }

    fn is_set(&self) -> bool {
        self.lock().is_some()
    }
}

fn node_task(fx: &Fx) -> Task {
    let (run_fx, resume_fx, abort_fx) = (fx.clone(), fx.clone(), fx.clone());
    define_task(
        "test.node",
        1,
        |_| Ok(json!({"phase": "run"})),
        move |task, runtime, context| {
            let fx = abort_fx.clone();
            async move {
                let name = name_of(&task);
                fx.log.lock().push(format!("abort:{name}"));
                match fx.behavior(&name).abort {
                    Some(abort) => abort(runtime, context).await,
                    None => set(&runtime, &context, aborted_with(&name)).await,
                }
            }
        },
    )
    .phase("run", move |task, runtime, context| {
        let fx = run_fx.clone();
        async move {
            let name = name_of(&task);
            fx.log.lock().push(format!("run:{name}"));
            if let Some(run) = fx.behavior(&name).run {
                return run(runtime, context).await;
            }
            let signal = runtime.signal();
            let ending = tokio::select! {
                ending = fx.gates.wait(&name) => ending,
                _ = signal.wait() => return Err(Error::msg("aborted")),
            };
            if ending == Ending::Throw {
                return Err(Error::msg(format!("{name} threw")));
            }
            set(&runtime, &context, end(ending, &name)).await
        }
    })
    .phase("resume", move |task, runtime, context| {
        let fx = resume_fx.clone();
        async move {
            let name = name_of(&task);
            fx.log.lock().push(format!("resume:{name}"));
            if let Some(resume) = fx.behavior(&name).resume {
                let round = checkpoint_of(&task)["round"].as_u64().unwrap_or(0);
                return resume(runtime, context, round).await;
            }
            set(&runtime, &context, end(Ending::Completed, &name)).await
        }
    })
    .build()
}

/// Everything a test needs from one open Harness.
pub struct Env {
    pub fx: Fx,
    pub setup: Setup,
    pub harness: Harness,
    pub root: Conversation,
}

impl Env {
    pub async fn new() -> Env {
        Env::on(memory()).await
    }

    pub async fn on(storage: Arc<dyn Storage>) -> Env {
        let fx = Fx::new();
        let setup = setup();
        install(
            &setup.registry,
            Extension::new("tasks").with_task(fx.node()),
        );
        let (harness, root) = boot(storage, &setup).await;
        Env {
            fx,
            setup,
            harness,
            root,
        }
    }

    /// A fresh `Fx` and `Setup` with the node task installed, before any Harness opens (for seeding records).
    pub fn parts() -> (Fx, Setup) {
        let fx = Fx::new();
        let setup = setup();
        install(
            &setup.registry,
            Extension::new("tasks").with_task(fx.node()),
        );
        (fx, setup)
    }

    /// Open a Harness over `storage` with ready `parts`.
    pub async fn with(fx: Fx, setup: Setup, storage: Arc<dyn Storage>) -> Env {
        let (harness, root) = boot(storage, &setup).await;
        Env {
            fx,
            setup,
            harness,
            root,
        }
    }

    /// Open a new Harness over `storage` with the same registry and gates.
    pub async fn reopened(self, storage: Arc<dyn Storage>) -> Env {
        let (harness, root) = boot(storage, &self.setup).await;
        Env {
            harness,
            root,
            ..self
        }
    }

    pub async fn close(&self) {
        self.harness.close(ctx()).await.unwrap();
    }

    pub async fn start(&self, name: &str) -> TaskId {
        start(&self.root, &self.fx, name, own()).await
    }

    pub async fn start_as(
        &self,
        conversation: &Conversation,
        name: &str,
        options: TaskOptions,
    ) -> TaskId {
        start(conversation, &self.fx, name, options).await
    }

    pub async fn state(&self, id: TaskId) -> TaskState {
        self.record(id).await.state
    }

    pub async fn status(&self, id: TaskId) -> TaskStatus {
        self.record(id).await.state.status()
    }

    pub async fn record(&self, id: TaskId) -> TaskRecord {
        self.harness
            .get_task(id, ctx())
            .await
            .unwrap()
            .expect("task exists")
    }

    /// The outcome status once `id` is terminal.
    pub async fn outcome(&self, id: TaskId) -> &'static str {
        outcome_status(&self.harness.wait_for_task(id, ctx()).await.unwrap())
    }

    pub async fn until_status(&self, id: TaskId, status: TaskStatus) {
        let harness = self.harness.clone();
        wait_for(|| {
            let harness = harness.clone();
            async move {
                harness
                    .get_task(id, ctx())
                    .await
                    .unwrap()
                    .is_some_and(|record| record.state.status() == status)
            }
        })
        .await;
    }

    pub async fn until_logged(&self, line: &str) {
        let fx = self.fx.clone();
        let line = line.to_owned();
        wait_for(|| {
            let (fx, line) = (fx.clone(), line.clone());
            async move { fx.logged(&line) }
        })
        .await;
    }

    pub async fn until_abort_marked(&self, id: TaskId) {
        let harness = self.harness.clone();
        wait_for(|| {
            let harness = harness.clone();
            async move {
                harness
                    .get_task(id, ctx())
                    .await
                    .unwrap()
                    .is_some_and(|record| record.abort_requested)
            }
        })
        .await;
    }
}

pub async fn boot(storage: Arc<dyn Storage>, setup: &Setup) -> (Harness, Conversation) {
    let harness = open(storage, setup).await;
    let root = harness.root(None, ctx()).await.unwrap();
    harness.resume().unwrap();
    (harness, root)
}

pub async fn until_slot(slot: &Slot) {
    let slot = slot.clone();
    wait_for(|| {
        let slot = slot.clone();
        async move { slot.is_set() }
    })
    .await;
}

pub fn failed_state(message: &str) -> TaskState {
    TaskState::Terminal {
        outcome: TaskOutcome::Failed {
            error: TaskOutcomeError {
                message: message.into(),
                detail: None,
            },
            result: None,
        },
    }
}

pub fn outcome_name(outcome: &TaskOutcome) -> &'static str {
    match outcome {
        TaskOutcome::Completed { .. } => "completed",
        TaskOutcome::Failed { .. } => "failed",
        TaskOutcome::Aborted { .. } => "aborted",
        TaskOutcome::Orphaned { .. } => "orphaned",
        TaskOutcome::Faulted { .. } => "faulted",
    }
}

/// The message of a faulted terminal record; fails for any other outcome.
#[track_caller]
pub fn faulted_message(record: &TaskRecord) -> String {
    match outcome_of(record) {
        TaskOutcome::Faulted { error } => error.message,
        other => panic!("expected a faulted outcome, got {other:?}"),
    }
}

/// The ID of `slot` once set.
pub async fn slot_wait(slot: &Slot) -> TaskId {
    until_slot(slot).await;
    slot.get()
}

/// What `parent_of` records.
#[derive(Clone)]
pub struct Found {
    pub ids: Arc<Mutex<Vec<TaskId>>>,
    pub outcomes: Arc<Mutex<Vec<String>>>,
}

/// Script `parent` to spawn `children` in one commit and wait on them with `policy`; it records their outcomes.
pub fn parent_of(fx: &Fx, parent: &str, children: &[&str], policy: JoinPolicy) -> Found {
    let found = Found {
        ids: Arc::new(Mutex::new(Vec::new())),
        outcomes: Arc::new(Mutex::new(Vec::new())),
    };
    let children: Vec<String> = children.iter().map(|name| (*name).to_owned()).collect();
    {
        let (fx, found) = (fx.clone(), found.clone());
        fx.clone().script_run(parent, move |runtime, context| {
            let (fx, found, children) = (fx.clone(), found.clone(), children.clone());
            async move {
                let owner = runtime.task_id();
                runtime
                    .commit(
                        move |tx, _| async move {
                            let mut ids = Vec::new();
                            for name in &children {
                                ids.push(spawn_child(&tx, &fx, owner, name).await?);
                            }
                            *found.ids.lock() = ids.clone();
                            Ok(Some(wait_on(&ids, policy, 1)))
                        },
                        &context,
                    )
                    .await
            }
        });
    }
    {
        let (fx, found, parent) = (fx.clone(), found.clone(), parent.to_owned());
        fx.clone()
            .script_resume(&parent.clone(), move |runtime, context, _| {
                let (found, parent) = (found.clone(), parent.clone());
                async move {
                    let ids = found.ids.lock().clone();
                    let outcomes = runtime.outcomes(&ids, &context).await?;
                    *found.outcomes.lock() = outcomes
                        .iter()
                        .map(|outcome| outcome_name(outcome).to_owned())
                        .collect();
                    set(&runtime, &context, end(Ending::Completed, &parent)).await
                }
            });
    }
    found
}

/// Script `name` to spawn `child` and then complete, holding while the child lives.
pub fn spawn_and_finish(fx: &Fx, name: &str, child: &str) -> Slot {
    let found = slot();
    let (fx, sink, child) = (fx.clone(), found.clone(), child.to_owned());
    fx.clone().script_run(name, move |runtime, context| {
        let (fx, sink, child) = (fx.clone(), sink.clone(), child.clone());
        async move {
            let owner = runtime.task_id();
            runtime
                .commit(
                    move |tx, _| async move {
                        sink.put(spawn_child(&tx, &fx, owner, &child).await?);
                        Ok(Some(resume_running(1)))
                    },
                    &context,
                )
                .await
        }
    });
    found
}

/// Script `name` to spawn `child` and wait on it (`allSettled`); the child's ID lands in the slot.
pub fn spawn_and_wait(fx: &Fx, name: &str, child: &str) -> Slot {
    let found = slot();
    let (fx, sink, child) = (fx.clone(), found.clone(), child.to_owned());
    fx.clone().script_run(name, move |runtime, context| {
        let (fx, sink, child) = (fx.clone(), sink.clone(), child.clone());
        async move {
            let owner = runtime.task_id();
            runtime
                .commit(
                    move |tx, _| async move {
                        let id = spawn_child(&tx, &fx, owner, &child).await?;
                        sink.put(id);
                        Ok(Some(wait_on(&[id], JoinPolicy::AllSettled, 1)))
                    },
                    &context,
                )
                .await
        }
    });
    found
}

/// Script `name` to wait (`allSettled`) on the tasks in `slots`, once they are set.
pub fn waits_on(fx: &Fx, name: &str, slots: &[&Slot]) {
    let slots: Vec<Slot> = slots.iter().map(|slot| (*slot).clone()).collect();
    fx.script_run(name, move |runtime, context| {
        let slots = slots.clone();
        async move {
            let mut on = Vec::new();
            for slot in &slots {
                on.push(slot_wait(slot).await);
            }
            set(&runtime, &context, wait_on(&on, JoinPolicy::AllSettled, 1)).await
        }
    });
}

/// Create the tasks `names` (conversation-owned) in one commit, putting their IDs in `slots` inside the commit.
pub async fn create_all(conversation: &Conversation, fx: &Fx, names: &[&str], slots: &[&Slot]) {
    let fx = fx.clone();
    let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
    let slots: Vec<Slot> = slots.iter().map(|slot| (*slot).clone()).collect();
    conversation
        .commit(
            move |tx| async move {
                for (name, slot) in names.iter().zip(&slots) {
                    slot.put(create_node(&tx, &fx, name, own()).await?);
                }
                Ok(())
            },
            ctx(),
        )
        .await
        .unwrap();
}

/// A latch that stays set once set; any number of waiters.
#[derive(Clone)]
pub struct Latch(Arc<tokio::sync::watch::Sender<bool>>);

impl Latch {
    pub fn new() -> Latch {
        Latch(Arc::new(tokio::sync::watch::channel(false).0))
    }

    pub fn set(&self) {
        self.0.send_replace(true);
    }

    pub async fn wait(&self) {
        let mut receiver = self.0.subscribe();
        let _ = receiver.wait_for(|set| *set).await;
    }
}
