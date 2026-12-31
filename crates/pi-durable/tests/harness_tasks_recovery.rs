//! Port of `test/harness-tasks-recovery.test.ts`.
//!
//! Reopen cases run over `SqliteStorage` on a temporary file, as the TS file does; crash cases use `ControlledStorage`
//! (a crashed Harness is abandoned without `close`, its held commit never lands, a new Harness opens the same storage).
//!
//! Differences from the TS file:
//! - `Error.cause` strings: the Rust scheduler puts the cause (`missing_task`, `incompatible_task`) into the report
//!   message, so the handover test checks the messages for `(missing_task)` / `(incompatible_task)`.
//! - `defineTask` generics and `TaskRuntime` typing do not exist: tasks are erased to JSON checkpoints.
//! - `installOne(...).dispose()` is `Registry::uninstall("task:<name>")`.
//!
//! Dropped cases: none. "Harness open" overlaps `harness_lifecycle`, but is ported as written.
#![allow(dead_code)]

mod harness_boundary_support;
mod harness_more_support;
mod harness_support;
mod support;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use futures::future::BoxFuture;
use futures::FutureExt;
use harness_boundary_support::{aborted_next, completed_next};
use harness_more_support::{add_tool, noop_tool, Latch};
use harness_support::{install, setup, wait_for, Setup};
use parking_lot::Mutex;
use pi_chord::context::Context;
use pi_durable::harness::{
    define_task, Extension, Harness, HarnessOptions, NextTaskState, Task, TaskRuntime,
};
use pi_durable::ids::TaskId;
use pi_durable::session::Tx;
use pi_durable::storage::sqlite::{open_sqlite_storage, NodeSqliteStorageOptions};
use pi_durable::types::{
    EntryDraft, Storage, StorageWrite, TaskOptions, TaskOutcome, TaskOwnership, TaskQuery,
    TaskRecord, TaskState, TaskStatus,
};
use pi_durable::{Error, Result};
use serde_json::{json, Value};
use support::{flush, ControlledStorage, Gate};

use harness_support::ctx;

type Log = Arc<Mutex<Vec<String>>>;

fn new_log() -> Log {
    Arc::new(Mutex::new(Vec::new()))
}

fn log_of(log: &Log) -> Vec<String> {
    log.lock().clone()
}

fn temp_path() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("session.sqlite");
    (directory, path)
}

async fn sqlite(path: &Path) -> Arc<dyn Storage> {
    Arc::new(
        open_sqlite_storage(path, NodeSqliteStorageOptions::default())
            .await
            .expect("open sqlite"),
    )
}

/// A Harness over `storage` with `tasks` installed in a fresh registry; `now` replaces the clock.
async fn open_tasks(
    storage: Arc<dyn Storage>,
    tasks: &[Task],
    now: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
) -> (Harness, Setup) {
    let setup = setup();
    for task in tasks {
        add_task(&setup, task);
    }
    let harness = open_over(storage, &setup, now).await;
    (harness, setup)
}

async fn open_over(
    storage: Arc<dyn Storage>,
    setup: &Setup,
    now: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
) -> Harness {
    let settings = setup.settings.clone();
    let reports = setup.reports.clone();
    let mut options = HarnessOptions::new(setup.faux.clone(), setup.registry.clone());
    options.settings = Some(Arc::new(move || settings.lock().clone()));
    options.on_report = Some(Arc::new(move |error: &Error| {
        reports.lock().push(error.to_string())
    }));
    options.now = now;
    Harness::open(storage, options, ctx())
        .await
        .expect("open harness")
}

fn add_task(setup: &Setup, task: &Task) {
    install(
        &setup.registry,
        Extension::new(format!("task:{}", task.definition.name)).with_task(task.clone()),
    );
}

fn remove_task(setup: &Setup, name: &str) {
    setup
        .registry
        .uninstall(&format!("task:{name}"))
        .expect("uninstall task");
}

async fn create_in(harness: &Harness, task: &Task, input: Value) -> TaskId {
    let root = harness.root(None, ctx()).await.expect("root");
    let task = task.clone();
    root.commit(
        move |tx: Tx| async move {
            tx.create_task(&task, input, TaskOptions::new(TaskOwnership::Conversation))
                .await
        },
        ctx(),
    )
    .await
    .expect("create task")
}

async fn task_of(harness: &Harness, id: TaskId) -> TaskRecord {
    harness
        .get_task(id, ctx())
        .await
        .expect("get task")
        .expect("task exists")
}

fn status_of(record: &TaskRecord) -> TaskStatus {
    record.state.status()
}

fn outcome(record: &TaskRecord) -> TaskOutcome {
    match &record.state {
        TaskState::Terminal { outcome } => outcome.clone(),
        other => panic!("not terminal: {other:?}"),
    }
}

fn aborted_with(reason: &str) -> NextTaskState {
    aborted_next(Some(reason))
}

fn aborting_with(
    reason: &'static str,
) -> impl Fn(TaskRecord, TaskRuntime, Context) -> BoxFuture<'static, Result<()>> + Send + Sync + 'static
{
    move |_task, runtime, context| {
        async move {
            runtime
                .commit(
                    move |_, _| async move { Ok(Some(aborted_with(reason))) },
                    &context,
                )
                .await
        }
        .boxed()
    }
}

async fn wait_log(log: &Log, len: usize) {
    let log = log.clone();
    wait_for(|| {
        let log = log.clone();
        async move { log.lock().len() >= len }
    })
    .await;
}

fn aborted_outcome(reason: &str) -> TaskOutcome {
    TaskOutcome::Aborted {
        reason: Some(reason.into()),
        result: None,
    }
}

/// Fake external service whose operations are idempotent by request key.
struct TransferService {
    applied: Mutex<HashMap<String, u64>>,
    calls: AtomicUsize,
}

impl TransferService {
    fn new() -> Arc<TransferService> {
        Arc::new(TransferService {
            applied: Mutex::new(HashMap::new()),
            calls: AtomicUsize::new(0),
        })
    }

    fn apply(&self, key: &str, amount: u64) -> u64 {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self
            .applied
            .lock()
            .entry(key.to_owned())
            .or_insert(amount * 10)
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

/// Intent/effect/outcome task: `prepare` commits the intent, `apply` performs the effect and commits the outcome.
/// While `interrupt_first` is set, the first `apply` blocks after the effect until the invocation is signalled.
fn transfer_task(service: Arc<TransferService>, interrupt_first: Arc<AtomicBool>) -> Task {
    define_task("test.transfer", 1, |_| Ok(json!({"phase": "prepare"})), |_task, runtime, context| async move {
        runtime.commit(|_, _| async { Ok(Some(NextTaskState::aborted(None))) }, &context).await
    })
    .phase("prepare", |task, runtime, context| async move {
        runtime.memo_or_set("requested", task.input["amount"].clone(), &context).await?;
        let key = format!("transfer-{}", task.id);
        runtime
            .commit(move |_, _| async move { Ok(Some(NextTaskState::running(&json!({"phase": "apply", "key": key}))?)) }, &context)
            .await
    })
    .phase("apply", move |task, runtime, context| {
        let (service, interrupt_first) = (service.clone(), interrupt_first.clone());
        async move {
            let key = task.state_key();
            let receipt = service.apply(&key, task.input["amount"].as_u64().unwrap());
            if interrupt_first.swap(false, Ordering::SeqCst) {
                runtime.signal().wait().await;
                return Err(Error::msg("aborted"));
            }
            runtime.commit(move |_, _| async move { Ok(Some(completed_next(json!({"receipt": receipt})))) }, &context).await
        }
    })
    .build()
}

trait CheckpointKey {
    fn state_key(&self) -> String;
}

impl CheckpointKey for TaskRecord {
    fn state_key(&self) -> String {
        pi_durable::harness::task::checkpoint_of(self)["key"]
            .as_str()
            .expect("checkpoint key")
            .to_owned()
    }
}

fn phase_step() -> Value {
    json!({"phase": "run"})
}

/// A versioned one-phase task that completes with `result`, optionally migrating older records.
fn versioned(
    version: u32,
    result: &'static str,
    migrate: Option<Arc<dyn Fn(u32) -> Result<(Value, Value)> + Send + Sync>>,
) -> Task {
    let builder = define_task(
        "test.versioned",
        version,
        |_| Ok(phase_step()),
        aborting_with(result),
    )
    .phase("run", move |_task, runtime, context| async move {
        runtime
            .commit(
                move |_, _| async move { Ok(Some(completed_next(json!(result)))) },
                &context,
            )
            .await
    });
    let builder = match migrate {
        Some(migrate) => builder.migrate(move |_input, _checkpoint, from| migrate(from)),
        None => builder,
    };
    builder.build()
}

fn count_matching(setup: &Setup, needle: &str) -> usize {
    setup
        .reports
        .lock()
        .iter()
        .filter(|report| report.contains(needle))
        .count()
}

#[tokio::test]
async fn resumes_an_intent_effect_outcome_task_interrupted_after_its_intent_across_close_and_reopen(
) {
    let (_directory, path) = temp_path();
    let service = TransferService::new();
    let transfer = transfer_task(service.clone(), Arc::new(AtomicBool::new(true)));

    let (first, _) = open_tasks(sqlite(&path).await, &[transfer.clone()], None).await;
    let id = create_in(&first, &transfer, json!({"amount": 7})).await;
    first.resume().unwrap();
    wait_for(|| {
        let service = service.clone();
        async move { service.calls() == 1 }
    })
    .await;
    first.close(ctx()).await.unwrap();

    let (second, _) = open_tasks(sqlite(&path).await, &[transfer.clone()], None).await;
    // Open reconciled `running` to `pending` and kept the checkpoint and memos; nothing ran yet.
    let reopened = task_of(&second, id).await;
    assert!(!reopened.abort_requested);
    assert_eq!(reopened.memos.as_ref().unwrap()["requested"], json!(7));
    assert_eq!(
        reopened.state,
        TaskState::Pending {
            checkpoint: json!({"phase": "apply", "key": format!("transfer-{id}")})
        }
    );
    assert_eq!(service.calls(), 1);
    second.resume().unwrap();
    let receipt = second.wait_for_task(id, ctx()).await.unwrap();
    assert_eq!(
        outcome(&receipt),
        TaskOutcome::Completed {
            result: json!({"receipt": 70})
        }
    );
    assert_eq!(service.calls(), 2);
    assert_eq!(service.applied.lock().len(), 1);
    second.close(ctx()).await.unwrap();

    let (third, _) = open_tasks(sqlite(&path).await, &[transfer.clone()], None).await;
    assert_eq!(task_of(&third, id).await, receipt);
    third.close(ctx()).await.unwrap();
}

// #10549
#[tokio::test]
async fn keeps_a_tasks_started_at_across_close_and_reopen_and_stamps_ended_at_when_it_settles() {
    let (_directory, path) = temp_path();
    let service = TransferService::new();
    let transfer = transfer_task(service.clone(), Arc::new(AtomicBool::new(true)));
    let clock = Arc::new(std::sync::atomic::AtomicU64::new(2_000));
    let now: Arc<dyn Fn() -> u64 + Send + Sync> = {
        let clock = clock.clone();
        Arc::new(move || clock.load(Ordering::SeqCst))
    };

    let (first, _) = open_tasks(sqlite(&path).await, &[transfer.clone()], Some(now.clone())).await;
    let id = create_in(&first, &transfer, json!({"amount": 7})).await;
    first.resume().unwrap();
    wait_for(|| {
        let service = service.clone();
        async move { service.calls() == 1 }
    })
    .await;
    clock.store(3_000, Ordering::SeqCst);
    first.close(ctx()).await.unwrap();

    clock.store(9_000, Ordering::SeqCst);
    let (second, _) = open_tasks(sqlite(&path).await, &[transfer.clone()], Some(now)).await;
    let reopened = task_of(&second, id).await;
    assert_eq!(
        (status_of(&reopened), reopened.started_at, reopened.ended_at),
        (TaskStatus::Pending, Some(2_000), None)
    );
    second.resume().unwrap();
    let receipt = second.wait_for_task(id, ctx()).await.unwrap();
    assert_eq!(
        (receipt.started_at, receipt.ended_at),
        (Some(2_000), Some(9_000))
    );
    second.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn resumes_abort_work_after_close_at_every_direct_task_abort_stage() {
    let (_directory, path) = temp_path();
    let log = new_log();
    let abort_block = Arc::new(AtomicBool::new(true));
    let abort_reached = Latch::new();
    let run_release = Latch::new();
    let abortable = {
        let (log_run, run_release) = (log.clone(), run_release.clone());
        let (log_abort, abort_block, abort_reached) =
            (log.clone(), abort_block.clone(), abort_reached.clone());
        define_task(
            "test.abortable",
            1,
            |_| Ok(phase_step()),
            move |_task, runtime, context| {
                let (log, abort_block, abort_reached) = (
                    log_abort.clone(),
                    abort_block.clone(),
                    abort_reached.clone(),
                );
                async move {
                    log.lock().push("abort".into());
                    if abort_block.load(Ordering::SeqCst) {
                        abort_reached.set();
                        runtime.signal().wait().await;
                        return Err(Error::msg("aborted"));
                    }
                    runtime
                        .commit(|_, _| async { Ok(Some(aborted_with("stop"))) }, &context)
                        .await
                }
            },
        )
        .phase("run", move |_task, _runtime, _context| {
            let (log, run_release) = (log_run.clone(), run_release.clone());
            async move {
                log.lock().push("run".into());
                // Ignores the abort signal until released, so the mark is durable while the run is active.
                run_release.wait().await;
                Ok(())
            }
        })
        .build()
    };

    // Stage 1: the mark is committed while the run invocation is still active.
    let (opened, _) = open_tasks(sqlite(&path).await, &[abortable.clone()], None).await;
    let id = create_in(&opened, &abortable, Value::Null).await;
    opened.resume().unwrap();
    wait_log(&log, 1).await;
    let aborting = {
        let harness = opened.clone();
        tokio::spawn(async move { harness.abort_task(id, ctx()).await })
    };
    wait_for(|| {
        let opened = opened.clone();
        async move { task_of(&opened, id).await.abort_requested }
    })
    .await;
    let closing = {
        let harness = opened.clone();
        tokio::spawn(async move { harness.close(ctx()).await })
    };
    run_release.set();
    closing.await.unwrap().unwrap();
    assert_eq!(format!("{:?}", aborting.await.unwrap().unwrap()), "Marked");
    assert_eq!(log_of(&log), ["run"]);

    // Stage 2: reopen dispatches the abort invocation, never the run; close while it is active.
    let (opened, _) = open_tasks(sqlite(&path).await, &[abortable.clone()], None).await;
    let reopened = task_of(&opened, id).await;
    assert!(reopened.abort_requested);
    assert_eq!(status_of(&reopened), TaskStatus::Pending);
    opened.resume().unwrap();
    abort_reached.wait().await;
    opened.close(ctx()).await.unwrap();
    assert_eq!(log_of(&log), ["run", "abort"]);

    // Stage 3: a fresh abort invocation settles the task.
    abort_block.store(false, Ordering::SeqCst);
    let (opened, _) = open_tasks(sqlite(&path).await, &[abortable.clone()], None).await;
    opened.resume().unwrap();
    assert_eq!(
        outcome(&opened.wait_for_task(id, ctx()).await.unwrap()),
        aborted_outcome("stop")
    );
    opened.close(ctx()).await.unwrap();
    assert_eq!(log_of(&log), ["run", "abort", "abort"]);

    // Stage 4: the terminal receipt survives reopen and nothing runs again.
    let (opened, _) = open_tasks(sqlite(&path).await, &[abortable.clone()], None).await;
    opened.resume().unwrap();
    flush().await;
    assert_eq!(
        format!("{:?}", opened.abort_task(id, ctx()).await.unwrap()),
        "Terminal"
    );
    opened.close(ctx()).await.unwrap();
    assert_eq!(log_of(&log), ["run", "abort", "abort"]);
}

mod crash {
    use super::*;

    /// A task whose run ignores its signal and whose abort handler blocks while `block_abort` is set.
    pub fn crash_task(log: &Log, block_abort: bool) -> Task {
        let (log_run, log_abort) = (log.clone(), log.clone());
        define_task(
            "test.crash",
            1,
            |_| Ok(phase_step()),
            move |_task, runtime, context| {
                let log = log_abort.clone();
                async move {
                    log.lock().push("abort".into());
                    if block_abort {
                        std::future::pending::<()>().await;
                    }
                    runtime
                        .commit(
                            |_, _| async { Ok(Some(aborted_with("recovered"))) },
                            &context,
                        )
                        .await
                }
            },
        )
        .phase("run", move |_task, _runtime, _context| {
            let log = log_run.clone();
            async move {
                log.lock().push("run".into());
                std::future::pending::<()>().await;
                Ok(())
            }
        })
        .build()
    }

    pub async fn recover(storage: &Arc<ControlledStorage>, log: &Log) -> (Harness, TaskId) {
        storage.crash();
        let dyn_storage: Arc<dyn Storage> = storage.clone();
        let (harness, _) = open_tasks(dyn_storage, &[crash_task(log, false)], None).await;
        let page = harness
            .commit(
                |tx| async move {
                    tx.scan_tasks(
                        &TaskQuery {
                            kind: Some("test.crash".into()),
                            ..Default::default()
                        },
                        1,
                        None,
                    )
                    .await
                },
                ctx(),
            )
            .await
            .unwrap();
        let id = page.items[0].id;
        (harness, id)
    }

    pub async fn crashed_run(log: &Log) -> (Arc<ControlledStorage>, Harness, TaskId) {
        let storage = ControlledStorage::new();
        let dyn_storage: Arc<dyn Storage> = storage.clone();
        let crash = crash_task(log, true);
        let (harness, _) = open_tasks(dyn_storage, &[crash.clone()], None).await;
        let id = create_in(&harness, &crash, Value::Null).await;
        harness.resume().unwrap();
        wait_log(log, 1).await;
        (storage, harness, id)
    }
}

#[tokio::test]
async fn crash_while_the_mark_commit_is_in_storage_the_run_resumes() {
    let log = new_log();
    let (storage, harness, id) = crash::crashed_run(&log).await;
    let held = storage.hold_commits();
    {
        let harness = harness.clone();
        tokio::spawn(async move { harness.abort_task(id, ctx()).await });
    }
    held.entered().await;
    let (recovered, _) = crash::recover(&storage, &log).await;
    let record = task_of(&recovered, id).await;
    assert!(!record.abort_requested);
    assert_eq!(status_of(&record), TaskStatus::Pending);
    recovered.resume().unwrap();
    wait_log(&log, 2).await;
    assert_eq!(log_of(&log), ["run", "run"]);
}

#[tokio::test]
async fn crash_after_the_mark_before_the_run_joins_only_the_abort_handler_runs() {
    let log = new_log();
    let (storage, harness, id) = crash::crashed_run(&log).await;
    // The run ignores its signal, so abort_task never finishes joining it.
    let joined = Arc::new(AtomicBool::new(false));
    {
        let (harness, joined) = (harness.clone(), joined.clone());
        tokio::spawn(async move {
            let _ = harness.abort_task(id, ctx()).await;
            joined.store(true, Ordering::SeqCst);
        });
    }
    wait_for(|| {
        let harness = harness.clone();
        async move { task_of(&harness, id).await.abort_requested }
    })
    .await;
    flush().await;
    assert!(!joined.load(Ordering::SeqCst));
    let (recovered, _) = crash::recover(&storage, &log).await;
    let record = task_of(&recovered, id).await;
    assert!(record.abort_requested);
    assert_eq!(status_of(&record), TaskStatus::Pending);
    recovered.resume().unwrap();
    assert_eq!(
        outcome(&recovered.wait_for_task(id, ctx()).await.unwrap()),
        aborted_outcome("recovered")
    );
    assert_eq!(log_of(&log), ["run", "abort"]);
    recovered.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn crash_while_the_abort_handler_runs_a_fresh_abort_invocation_settles_the_task() {
    let log = new_log();
    let storage = ControlledStorage::new();
    let dyn_storage: Arc<dyn Storage> = storage.clone();
    let crash = crash::crash_task(&log, true);
    let (harness, _) = open_tasks(dyn_storage, &[crash.clone()], None).await;
    let id = create_in(&harness, &crash, Value::Null).await;
    harness.abort_task(id, ctx()).await.unwrap();
    harness.resume().unwrap();
    wait_log(&log, 1).await;
    assert_eq!(log_of(&log), ["abort"]);
    assert_eq!(status_of(&task_of(&harness, id).await), TaskStatus::Running);
    let (recovered, _) = crash::recover(&storage, &log).await;
    recovered.resume().unwrap();
    assert_eq!(
        outcome(&recovered.wait_for_task(id, ctx()).await.unwrap()),
        aborted_outcome("recovered")
    );
    assert_eq!(log_of(&log), ["abort", "abort"]);
    recovered.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn crash_while_the_abort_outcome_is_in_storage_the_abort_handler_runs_again() {
    let log = new_log();
    let storage = ControlledStorage::new();
    let dyn_storage: Arc<dyn Storage> = storage.clone();
    let reached = Latch::new();
    let proceed = Latch::new();
    let crash = {
        let (log, reached, proceed) = (log.clone(), reached.clone(), proceed.clone());
        define_task(
            "test.crash",
            1,
            |_| Ok(phase_step()),
            move |_task, runtime, context| {
                let (log, reached, proceed) = (log.clone(), reached.clone(), proceed.clone());
                async move {
                    log.lock().push("abort".into());
                    reached.set();
                    proceed.wait().await;
                    runtime
                        .commit(|_, _| async { Ok(Some(aborted_with("lost"))) }, &context)
                        .await
                }
            },
        )
        .phase("run", |_task, _runtime, _context| async { Ok(()) })
        .build()
    };
    let (harness, _) = open_tasks(dyn_storage, &[crash.clone()], None).await;
    let id = create_in(&harness, &crash, Value::Null).await;
    harness.abort_task(id, ctx()).await.unwrap();
    harness.resume().unwrap();
    reached.wait().await;
    let held = storage.hold_commits();
    proceed.set();
    held.entered().await;
    let (recovered, _) = crash::recover(&storage, &log).await;
    recovered.resume().unwrap();
    assert_eq!(
        outcome(&recovered.wait_for_task(id, ctx()).await.unwrap()),
        aborted_outcome("recovered")
    );
    assert_eq!(log_of(&log), ["abort", "abort"]);
    recovered.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn crash_after_the_terminal_outcome_nothing_runs_again() {
    let log = new_log();
    let storage = ControlledStorage::new();
    let dyn_storage: Arc<dyn Storage> = storage.clone();
    let crash = crash::crash_task(&log, false);
    let (harness, _) = open_tasks(dyn_storage, &[crash.clone()], None).await;
    let id = create_in(&harness, &crash, Value::Null).await;
    harness.abort_task(id, ctx()).await.unwrap();
    harness.resume().unwrap();
    harness.wait_for_task(id, ctx()).await.unwrap();
    let (recovered, _) = crash::recover(&storage, &log).await;
    recovered.resume().unwrap();
    flush().await;
    assert_eq!(log_of(&log), ["abort"]);
    assert_eq!(
        task_of(&recovered, id).await.state,
        TaskState::Terminal {
            outcome: aborted_outcome("recovered")
        }
    );
    recovered.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn crash_while_the_reservation_commit_is_in_storage_the_task_is_still_pending() {
    let log = new_log();
    let storage = ControlledStorage::new();
    let dyn_storage: Arc<dyn Storage> = storage.clone();
    let crash = crash::crash_task(&log, false);
    let (harness, _) = open_tasks(dyn_storage, &[crash.clone()], None).await;
    let id = create_in(&harness, &crash, Value::Null).await;
    let held = storage.hold_commits();
    harness.resume().unwrap();
    held.entered().await;
    let (recovered, _) = crash::recover(&storage, &log).await;
    assert_eq!(
        status_of(&task_of(&recovered, id).await),
        TaskStatus::Pending
    );
    assert!(log_of(&log).is_empty());
    recovered.abort_task(id, ctx()).await.unwrap();
    recovered.resume().unwrap();
    recovered.wait_for_task(id, ctx()).await.unwrap();
    assert_eq!(log_of(&log), ["abort"]);
    recovered.close(ctx()).await.unwrap();
}

mod blocked {
    use super::*;
    use pi_durable::documents::define_doc;
    use pi_durable::types::{DocumentSemantics, JsonObject};

    #[tokio::test]
    async fn keeps_a_task_with_a_missing_definition_pending_and_live_for_idle_waits_until_registration(
    ) {
        let v1 = versioned(1, "v1", None);
        let (harness, setup) = open_tasks(
            Arc::new(pi_durable::storage::MemoryStorage::new()),
            &[],
            None,
        )
        .await;
        let id = create_in(&harness, &v1, Value::Null).await;
        harness.resume().unwrap();
        flush().await;
        assert_eq!(status_of(&task_of(&harness, id).await), TaskStatus::Pending);
        let idle = {
            let harness = harness.clone();
            tokio::spawn(async move { harness.wait_for_idle(ctx()).await })
        };
        flush().await;
        add_task(&setup, &v1);
        idle.await.unwrap().unwrap();
        assert_eq!(
            task_of(&harness, id).await.state,
            TaskState::Terminal {
                outcome: TaskOutcome::Completed {
                    result: json!("v1")
                }
            }
        );
        harness.close(ctx()).await.unwrap();
    }

    #[tokio::test]
    async fn keeps_a_task_stored_by_a_newer_version_pending_until_a_fitting_definition_is_registered(
    ) {
        let (harness, setup) = open_tasks(
            Arc::new(pi_durable::storage::MemoryStorage::new()),
            &[versioned(1, "old", None)],
            None,
        )
        .await;
        let id = create_in(&harness, &versioned(2, "new", None), Value::Null).await;
        harness.resume().unwrap();
        flush().await;
        assert_eq!(status_of(&task_of(&harness, id).await), TaskStatus::Pending);
        // The same extension name replaces the old one in place.
        add_task(&setup, &versioned(2, "new", None));
        assert_eq!(
            outcome(&harness.wait_for_task(id, ctx()).await.unwrap()),
            TaskOutcome::Completed {
                result: json!("new")
            }
        );
        harness.close(ctx()).await.unwrap();
    }

    #[tokio::test]
    async fn migrates_at_reservation_leaves_the_record_unchanged_when_migration_fails_and_retries_only_for_a_new_definition(
    ) {
        let (_directory, path) = temp_path();
        let (opened, _) = open_tasks(sqlite(&path).await, &[], None).await;
        let id = create_in(&opened, &versioned(1, "v1", None), Value::Null).await;
        opened.close(ctx()).await.unwrap();

        let failures = Arc::new(AtomicUsize::new(0));
        let failing = {
            let failures = failures.clone();
            versioned(
                2,
                "v2",
                Some(Arc::new(move |_| {
                    failures.fetch_add(1, Ordering::SeqCst);
                    Err(Error::msg("cannot migrate"))
                })),
            )
        };
        let (opened, setup) = open_tasks(sqlite(&path).await, &[failing], None).await;
        opened.resume().unwrap();
        wait_for(|| {
            let reports = setup.reports.clone();
            async move { reports.lock().len() == 1 }
        })
        .await;
        // An unrelated registry change wakes the scheduler without retrying the same failed definition.
        add_tool(&setup.registry, noop_tool("unrelated"));
        flush().await;
        assert_eq!(failures.load(Ordering::SeqCst), 1);
        assert_eq!(setup.reports.lock().len(), 1);
        assert!(
            setup.reports.lock()[0].contains("cannot migrate"),
            "{:?}",
            setup.reports.lock()
        );
        let record = task_of(&opened, id).await;
        assert_eq!(record.version, 1);
        assert_eq!(
            record.state,
            TaskState::Pending {
                checkpoint: phase_step()
            }
        );

        let migrations = Arc::new(Mutex::new(Vec::<u32>::new()));
        // The same extension name replaces the old one in place.
        add_task(
            &setup,
            &versioned(
                2,
                "v2",
                Some({
                    let migrations = migrations.clone();
                    Arc::new(move |from| {
                        migrations.lock().push(from);
                        Ok((Value::Null, phase_step()))
                    })
                }),
            ),
        );
        let receipt = opened.wait_for_task(id, ctx()).await.unwrap();
        assert_eq!(receipt.version, 2);
        assert_eq!(
            outcome(&receipt),
            TaskOutcome::Completed {
                result: json!("v2")
            }
        );
        assert_eq!(*migrations.lock(), [1]);
        opened.close(ctx()).await.unwrap();
    }

    #[tokio::test]
    async fn blocks_an_older_record_whose_newer_definition_has_no_migration() {
        let (_directory, path) = temp_path();
        let (opened, _) = open_tasks(sqlite(&path).await, &[], None).await;
        let id = create_in(&opened, &versioned(1, "v1", None), Value::Null).await;
        opened.close(ctx()).await.unwrap();
        let (opened, setup) =
            open_tasks(sqlite(&path).await, &[versioned(2, "v2", None)], None).await;
        opened.resume().unwrap();
        wait_for(|| {
            let reports = setup.reports.clone();
            async move { reports.lock().len() == 1 }
        })
        .await;
        assert!(
            setup.reports.lock()[0].contains("has no migration from 1"),
            "{:?}",
            setup.reports.lock()
        );
        let record = task_of(&opened, id).await;
        assert_eq!(record.version, 1);
        assert_eq!(status_of(&record), TaskStatus::Pending);
        opened.close(ctx()).await.unwrap();
    }

    #[tokio::test]
    async fn settles_an_aborted_blocked_task_as_orphaned_and_retires_its_documents() {
        let scratch = define_doc("test.orphan-scratch", 1, DocumentSemantics::Task, || {
            let mut object = JsonObject::new();
            object.insert("n".into(), json!(0));
            object
        })
        .build()
        .unwrap();
        let (harness, _) = open_tasks(
            Arc::new(pi_durable::storage::MemoryStorage::new()),
            &[],
            None,
        )
        .await;
        let root = harness.root(None, ctx()).await.unwrap();
        let task = versioned(1, "x", None);
        let id = {
            let scratch = scratch.clone();
            root.commit(
                move |tx: Tx| async move {
                    let created = tx
                        .create_task(
                            &task,
                            Value::Null,
                            TaskOptions::new(TaskOwnership::Conversation),
                        )
                        .await?;
                    let draft = tx.doc(&scratch, created).await?;
                    let mut object = draft.get()?;
                    object.insert("n".into(), json!(1));
                    draft.replace(object)?;
                    Ok(created)
                },
                ctx(),
            )
            .await
            .unwrap()
        };
        // Before resume: the marking commit settles the blocked task directly.
        assert_eq!(
            format!("{:?}", harness.abort_task(id, ctx()).await.unwrap()),
            "Marked"
        );
        assert_eq!(
            task_of(&harness, id).await.state,
            TaskState::Terminal {
                outcome: TaskOutcome::Orphaned {
                    reason: "missing_task".into()
                }
            }
        );
        assert!(harness
            .session()
            .snapshot(&scratch, id, ctx())
            .await
            .unwrap()
            .is_none());
        harness.close(ctx()).await.unwrap();
    }

    #[tokio::test]
    async fn orphans_a_marked_task_whose_definition_disappeared_while_its_run_was_active() {
        let reached = Latch::new();
        let running = {
            let reached = reached.clone();
            define_task(
                "test.vanishing",
                1,
                |_| Ok(phase_step()),
                |_task, _runtime, _context| async { Err(Error::msg("must not run")) },
            )
            .phase("run", move |_task, runtime, _context| {
                let reached = reached.clone();
                async move {
                    reached.set();
                    runtime.signal().wait().await;
                    Err(Error::msg("aborted"))
                }
            })
            .build()
        };
        let (harness, setup) = open_tasks(
            Arc::new(pi_durable::storage::MemoryStorage::new()),
            &[],
            None,
        )
        .await;
        add_task(&setup, &running);
        let id = create_in(&harness, &running, Value::Null).await;
        harness.resume().unwrap();
        reached.wait().await;
        remove_task(&setup, "test.vanishing");
        // An active run means the mark does not orphan directly; the scheduler orphans once the run has ended.
        assert_eq!(
            format!("{:?}", harness.abort_task(id, ctx()).await.unwrap()),
            "Marked"
        );
        assert_eq!(
            outcome(&harness.wait_for_task(id, ctx()).await.unwrap()),
            TaskOutcome::Orphaned {
                reason: "missing_task".into()
            }
        );
        harness.close(ctx()).await.unwrap();
    }

    #[tokio::test]
    async fn orphans_a_reopened_abort_marked_task_without_a_definition_once_scheduling_resumes() {
        let (_directory, path) = temp_path();
        let (opened, _) = open_tasks(sqlite(&path).await, &[versioned(1, "x", None)], None).await;
        let id = create_in(&opened, &versioned(1, "x", None), Value::Null).await;
        assert_eq!(
            format!("{:?}", opened.abort_task(id, ctx()).await.unwrap()),
            "Marked"
        );
        opened.close(ctx()).await.unwrap();

        let (opened, _) = open_tasks(sqlite(&path).await, &[], None).await;
        let record = task_of(&opened, id).await;
        assert!(record.abort_requested);
        assert_eq!(status_of(&record), TaskStatus::Pending);
        let idle = {
            let opened = opened.clone();
            tokio::spawn(async move { opened.wait_for_idle(ctx()).await })
        };
        opened.resume().unwrap();
        idle.await.unwrap().unwrap();
        assert_eq!(
            task_of(&opened, id).await.state,
            TaskState::Terminal {
                outcome: TaskOutcome::Orphaned {
                    reason: "missing_task".into()
                }
            }
        );
        opened.close(ctx()).await.unwrap();
    }
}

mod handover {
    use super::*;

    #[derive(Clone, Default)]
    pub struct Gates {
        pub a: Option<Latch>,
        pub b: Option<Latch>,
        pub on_end: Option<Arc<dyn Fn() + Send + Sync>>,
    }

    pub type MigrateFn = Arc<dyn Fn() -> Result<(Value, Value)> + Send + Sync>;

    fn advance(
        label: &'static str,
        phase: &'static str,
        next: &'static str,
        log: Log,
        gates: Gates,
    ) -> impl Fn(TaskRecord, TaskRuntime, Context) -> BoxFuture<'static, Result<()>>
           + Send
           + Sync
           + 'static {
        move |_task, runtime, context| {
            let (log, gates) = (log.clone(), gates.clone());
            async move {
                log.lock().push(format!("{label}:{phase} start"));
                let gate = if phase == "a" {
                    gates.a.clone()
                } else {
                    gates.b.clone()
                };
                if let Some(gate) = gate {
                    gate.wait().await;
                }
                runtime
                    .commit(
                        move |_, _| async move {
                            Ok(Some(NextTaskState::running(&json!({"phase": next}))?))
                        },
                        &context,
                    )
                    .await?;
                // Leave room for a wrongly dispatched successor before this invocation ends.
                flush().await;
                if let Some(on_end) = &gates.on_end {
                    on_end();
                }
                log.lock().push(format!("{label}:{phase} end"));
                Ok(())
            }
            .boxed()
        }
    }

    pub fn handover_task(
        label: &'static str,
        version: u32,
        log: &Log,
        gates: Gates,
        migrate: Option<MigrateFn>,
    ) -> Task {
        let log_c = log.clone();
        let log_abort = log.clone();
        let builder = define_task(
            "test.handover",
            version,
            |_| Ok(json!({"phase": "a"})),
            move |_task, runtime, context| {
                let log = log_abort.clone();
                async move {
                    log.lock().push(format!("{label}:abort"));
                    runtime
                        .commit(
                            move |_, _| async move { Ok(Some(aborted_with(label))) },
                            &context,
                        )
                        .await
                }
            },
        )
        .phase("a", advance(label, "a", "b", log.clone(), gates.clone()))
        .phase("b", advance(label, "b", "c", log.clone(), gates))
        .phase("c", move |_task, runtime, context| {
            let log = log_c.clone();
            async move {
                log.lock().push(format!("{label}:c"));
                runtime
                    .commit(
                        |_, _| async { Ok(Some(completed_next(Value::Null))) },
                        &context,
                    )
                    .await
            }
        });
        let builder = match migrate {
            Some(migrate) => builder.migrate(move |_i, _c, _from| migrate()),
            None => builder,
        };
        builder.build()
    }

    async fn start_handover(
        log: &Log,
        gates: Gates,
        storage: Arc<dyn Storage>,
    ) -> (Harness, Setup, TaskId) {
        let setup = setup();
        add_task(&setup, &handover_task("old", 1, log, gates, None));
        let harness = open_over(storage, &setup, None).await;
        let id = create_in(
            &harness,
            &handover_task("old", 1, log, Gates::default(), None),
            Value::Null,
        )
        .await;
        harness.resume().unwrap();
        wait_log(log, 1).await;
        (harness, setup, id)
    }

    fn mem() -> Arc<dyn Storage> {
        Arc::new(pi_durable::storage::MemoryStorage::new())
    }

    #[tokio::test]
    async fn hands_over_at_the_next_phase_boundary_to_a_same_version_replacement_without_overlap() {
        let log = new_log();
        let gate = Latch::new();
        let (harness, setup, id) = start_handover(
            &log,
            Gates {
                a: Some(gate.clone()),
                ..Default::default()
            },
            mem(),
        )
        .await;
        // The same extension name replaces the old one in place.
        add_task(
            &setup,
            &handover_task("new", 1, &log, Gates::default(), None),
        );
        gate.set();
        harness.wait_for_task(id, ctx()).await.unwrap();
        assert_eq!(
            log_of(&log),
            [
                "old:a start",
                "old:a end",
                "new:b start",
                "new:b end",
                "new:c"
            ]
        );
        harness.close(ctx()).await.unwrap();
    }

    #[tokio::test]
    async fn keeps_the_memos_across_a_handover() {
        let log = new_log();
        let gate = Latch::new();
        let reached = Latch::new();
        let memo_task = |label: &'static str| {
            let (log, gate, reached) = (log.clone(), gate.clone(), reached.clone());
            define_task(
                "test.handover-memo",
                1,
                |_| Ok(json!({"phase": "a"})),
                |_task, _runtime, _context| async { Ok(()) },
            )
            .phase("a", {
                let (gate, reached) = (gate.clone(), reached.clone());
                move |_task, runtime, context| {
                    let (gate, reached) = (gate.clone(), reached.clone());
                    async move {
                        runtime
                            .memo_or_set("picked", json!(label), &context)
                            .await?;
                        reached.set();
                        gate.wait().await;
                        runtime
                            .commit(
                                |_, _| async {
                                    Ok(Some(NextTaskState::running(&json!({"phase": "b"}))?))
                                },
                                &context,
                            )
                            .await
                    }
                }
            })
            .phase("b", move |_task, runtime, context| {
                let log = log.clone();
                async move {
                    // The candidate loses to the memo the old definition stored.
                    let picked = runtime
                        .memo_or_set("picked", json!(label), &context)
                        .await?;
                    log.lock()
                        .push(format!("{label}:b {}", picked.as_str().unwrap()));
                    runtime
                        .commit(
                            move |_, _| async move { Ok(Some(completed_next(picked))) },
                            &context,
                        )
                        .await
                }
            })
            .build()
        };
        let setup = setup();
        add_task(&setup, &memo_task("old"));
        let harness = open_over(mem(), &setup, None).await;
        let id = create_in(&harness, &memo_task("old"), Value::Null).await;
        harness.resume().unwrap();
        reached.wait().await;
        add_task(&setup, &memo_task("new"));
        gate.set();
        let receipt = harness.wait_for_task(id, ctx()).await.unwrap();
        assert_eq!(
            outcome(&receipt),
            TaskOutcome::Completed {
                result: json!("old")
            }
        );
        assert_eq!(log_of(&log), ["new:b old"]);
        harness.close(ctx()).await.unwrap();
    }

    #[tokio::test]
    async fn hands_over_to_a_newer_version_with_a_migration() {
        let log = new_log();
        let gate = Latch::new();
        let (harness, setup, id) = start_handover(
            &log,
            Gates {
                a: Some(gate.clone()),
                ..Default::default()
            },
            mem(),
        )
        .await;
        let migrate: MigrateFn = Arc::new(|| Ok((Value::Null, json!({"phase": "c"}))));
        add_task(
            &setup,
            &handover_task("v2", 2, &log, Gates::default(), Some(migrate)),
        );
        gate.set();
        let receipt = harness.wait_for_task(id, ctx()).await.unwrap();
        assert_eq!(receipt.version, 2);
        assert_eq!(log_of(&log), ["old:a start", "old:a end", "v2:c"]);
        harness.close(ctx()).await.unwrap();
    }

    #[tokio::test]
    async fn hands_over_to_a_newer_version_whose_migration_fails_and_leaves_the_task_blocked() {
        let log = new_log();
        let gate = Latch::new();
        let (harness, setup, id) = start_handover(
            &log,
            Gates {
                a: Some(gate.clone()),
                ..Default::default()
            },
            mem(),
        )
        .await;
        let migrate: MigrateFn = Arc::new(|| Err(Error::msg("broken migration")));
        add_task(
            &setup,
            &handover_task("broken", 2, &log, Gates::default(), Some(migrate)),
        );
        gate.set();
        wait_for(|| {
            let reports = setup.reports.clone();
            async move { reports.lock().len() == 1 }
        })
        .await;
        flush().await;
        let record = task_of(&harness, id).await;
        assert_eq!(record.version, 1);
        assert_eq!(
            record.state,
            TaskState::Pending {
                checkpoint: json!({"phase": "b"})
            }
        );
        assert_eq!(log_of(&log), ["old:a start", "old:a end"]);
        harness.close(ctx()).await.unwrap();
    }

    #[tokio::test]
    async fn keeps_running_under_the_old_definition_when_the_replacement_is_missing_or_cannot_take_the_task(
    ) {
        let log = new_log();
        let (gate_a, gate_b) = (Latch::new(), Latch::new());
        let (harness, setup, id) = start_handover(
            &log,
            Gates {
                a: Some(gate_a.clone()),
                b: Some(gate_b.clone()),
                ..Default::default()
            },
            mem(),
        )
        .await;
        remove_task(&setup, "test.handover");
        gate_a.set();
        wait_for(|| {
            let log = log.clone();
            async move { log.lock().iter().any(|line| line == "old:b start") }
        })
        .await;
        // A newer definition without a migration cannot take the task either.
        add_task(
            &setup,
            &handover_task("incompatible", 2, &log, Gates::default(), None),
        );
        gate_b.set();
        harness.wait_for_task(id, ctx()).await.unwrap();
        assert_eq!(
            log_of(&log),
            [
                "old:a start",
                "old:a end",
                "old:b start",
                "old:b end",
                "old:c"
            ]
        );
        let reports = setup.reports.lock().clone();
        assert_eq!(reports.len(), 2, "{reports:?}");
        assert!(reports[0].contains("(missing_task)"), "{reports:?}");
        assert!(reports[1].contains("(incompatible_task)"), "{reports:?}");
        harness.close(ctx()).await.unwrap();
    }

    #[tokio::test]
    async fn rejects_a_runtime_commit_of_the_old_invocation_queued_behind_its_handover_commit() {
        let log = new_log();
        let gate = Latch::new();
        let storage = ControlledStorage::new();
        let dyn_storage: Arc<dyn Storage> = storage.clone();
        let held: Arc<Mutex<Option<Gate>>> = Arc::default();
        let old_runtime: Arc<Mutex<Option<TaskRuntime>>> = Arc::default();
        let harness_ref: Arc<OnceLock<Harness>> = Arc::default();
        let old = {
            let (gate, held, old_runtime, harness_ref, storage) = (
                gate.clone(),
                held.clone(),
                old_runtime.clone(),
                harness_ref.clone(),
                storage.clone(),
            );
            define_task(
                "test.handover",
                1,
                |_| Ok(json!({"phase": "a"})),
                |_task, _runtime, _context| async { Ok(()) },
            )
            .phase("a", move |task, runtime, context| {
                let (gate, held, old_runtime, harness_ref, storage) = (
                    gate.clone(),
                    held.clone(),
                    old_runtime.clone(),
                    harness_ref.clone(),
                    storage.clone(),
                );
                async move {
                    *old_runtime.lock() = Some(runtime.clone());
                    gate.wait().await;
                    runtime
                        .commit(
                            |_, _| async {
                                Ok(Some(NextTaskState::running(&json!({"phase": "b"}))?))
                            },
                            &context,
                        )
                        .await?;
                    // Hold the line with an unrelated commit so the handover commit queues behind it.
                    *held.lock() = Some(storage.hold_commits());
                    let harness = harness_ref.get().expect("harness").clone();
                    let conversation = task.conversation_id;
                    tokio::spawn(async move {
                        let _ = harness
                            .commit(
                                move |tx| async move {
                                    tx.append_entry(conversation, EntryDraft::new("blocker"))
                                        .await
                                        .map(|_| ())
                                },
                                ctx(),
                            )
                            .await;
                    });
                    Ok(())
                }
            })
            .phase("b", |_task, _runtime, _context| async { Ok(()) })
            .phase("c", |_task, _runtime, _context| async { Ok(()) })
            .build()
        };
        let setup = setup();
        add_task(&setup, &old);
        let harness = open_over(dyn_storage, &setup, None).await;
        harness_ref.set(harness.clone()).ok();
        let id = create_in(&harness, &old, Value::Null).await;
        harness.resume().unwrap();
        wait_for(|| {
            let old_runtime = old_runtime.clone();
            async move { old_runtime.lock().is_some() }
        })
        .await;
        // The same extension name replaces the old one in place.
        add_task(
            &setup,
            &handover_task("new", 1, &log, Gates::default(), None),
        );
        gate.set();
        wait_for(|| {
            let held = held.clone();
            async move { held.lock().is_some() }
        })
        .await;
        let gate_held = held.lock().clone().unwrap();
        gate_held.entered().await;
        flush().await;
        // Queued behind the handover commit while the invocation has not ended yet.
        let runtime = old_runtime.lock().clone().unwrap();
        let late = tokio::spawn(async move {
            runtime
                .commit(
                    |_, _| async { Ok(Some(completed_next(Value::Null))) },
                    ctx(),
                )
                .await
        });
        flush().await;
        gate_held.release();
        let error = late.await.unwrap().unwrap_err().to_string();
        assert!(error.contains("invocation has ended"), "{error}");
        harness.wait_for_task(id, ctx()).await.unwrap();
        assert_eq!(log_of(&log), ["new:b start", "new:b end", "new:c"]);
        harness.close(ctx()).await.unwrap();
    }

    #[tokio::test]
    async fn preserves_an_abort_mark_that_races_the_handover_commit_the_new_definition_aborts() {
        let log = new_log();
        let gate = Latch::new();
        let storage = ControlledStorage::new();
        let dyn_storage: Arc<dyn Storage> = storage.clone();
        let held: Arc<Mutex<Option<Gate>>> = Arc::default();
        // The progress commit landed; hold the next commit, the handover, and queue the abort mark behind it.
        let gates = Gates {
            a: Some(gate.clone()),
            b: None,
            on_end: Some({
                let (held, storage) = (held.clone(), storage.clone());
                Arc::new(move || {
                    let mut held = held.lock();
                    if held.is_none() {
                        *held = Some(storage.hold_commits());
                    }
                })
            }),
        };
        let (harness, setup, id) = start_handover(&log, gates, dyn_storage).await;
        // The same extension name replaces the old one in place.
        add_task(
            &setup,
            &handover_task("new", 1, &log, Gates::default(), None),
        );
        gate.set();
        wait_for(|| {
            let held = held.clone();
            async move { held.lock().is_some() }
        })
        .await;
        let gate_held = held.lock().clone().unwrap();
        gate_held.entered().await;
        let aborting = {
            let harness = harness.clone();
            tokio::spawn(async move { harness.abort_task(id, ctx()).await })
        };
        flush().await;
        gate_held.release();
        assert_eq!(format!("{:?}", aborting.await.unwrap().unwrap()), "Marked");
        assert_eq!(
            outcome(&harness.wait_for_task(id, ctx()).await.unwrap()),
            aborted_outcome("new")
        );
        let states: Vec<String> = storage
            .commits
            .lock()
            .iter()
            .flatten()
            .filter_map(|write| match write {
                StorageWrite::Task { value } if value.id == id => Some(format!(
                    "{}{}",
                    format!("{:?}", value.state.status()).to_lowercase(),
                    if value.abort_requested { "+mark" } else { "" }
                )),
                _ => None,
            })
            .collect();
        // created, reserved, progress, handover, mark, abort reservation, aborted
        assert_eq!(
            states,
            [
                "pending",
                "running",
                "running",
                "pending",
                "pending+mark",
                "running+mark",
                "terminal+mark"
            ]
        );
        assert_eq!(log_of(&log), ["old:a start", "old:a end", "new:abort"]);
        harness.close(ctx()).await.unwrap();
    }
}

#[tokio::test]
async fn harness_open_releases_its_registry_subscription_and_closes_the_session_when_open_fails() {
    let storage = ControlledStorage::new();
    let dyn_storage: Arc<dyn Storage> = storage.clone();
    let log = new_log();
    let stuck = {
        let log = log.clone();
        define_task(
            "test.stuck",
            1,
            |_| Ok(phase_step()),
            |_task, _runtime, _context| async { Ok(()) },
        )
        .phase("run", move |_task, _runtime, _context| {
            let log = log.clone();
            async move {
                log.lock().push("run".into());
                std::future::pending::<()>().await;
                Ok(())
            }
        })
        .build()
    };
    // Leave a running task behind so open has a reconciliation commit to fail.
    let (first, _) = open_tasks(dyn_storage.clone(), &[stuck.clone()], None).await;
    create_in(&first, &stuck, Value::Null).await;
    first.resume().unwrap();
    wait_log(&log, 1).await;

    let reader = setup();
    storage.fail_next_commit(Error::msg("disk full"));
    let options = HarnessOptions::new(reader.faux.clone(), reader.registry.clone());
    let error = Harness::open(dyn_storage.clone(), options, ctx())
        .await
        .map(|_| ())
        .unwrap_err()
        .to_string();
    assert!(error.contains("disk full"), "{error}");
    assert_eq!(reader.registry.subscription_count(), 0);
    assert!(dyn_storage.task(TaskId(1), ctx()).await.is_err());
}
