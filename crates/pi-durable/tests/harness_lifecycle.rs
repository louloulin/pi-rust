//! Port of the open and close cases of `test/harness-lifecycle.test.ts` that the Rust API can express.
//!
//! Not ported: the tool/hook "ignores its signal" variants (the Rust task scheduler joins every invocation the same
//! way, covered here with a task handler), the SQLite reopen (uses `MemoryStorage::reopen`), the frame/watch cases
//! around close (covered by `harness_view`, `harness_task_graph` and `session_watches`), "rejects conversation and
//! Harness operations once close begins" (`harness_conversations`), "never schedules from a read-only viewer" (the Rust
//! Harness has no read-only mode), and the registry-at-resume case (the Rust scheduler reads the registry snapshot at
//! each resolution, covered by `harness_tasks`).
#![allow(dead_code)]

mod harness_support;
mod support;

use std::sync::Arc;
use std::time::Duration;

use harness_support::*;
use parking_lot::Mutex;
use pi_chord::context::{with_abort_signal, AbortController, Context};
use pi_durable::harness::{
    define_task, Conversation, Extension, Harness, HarnessOptions, NextTaskState, Task,
};
use pi_durable::ids::{ConversationId, TaskId};
use pi_durable::storage::MemoryStorage;
use pi_durable::types::{
    ConversationRecord, EntryDraft, Storage, StorageWrite, TaskOptions, TaskOwnership, TaskState,
};
use pi_durable::Error;
use serde_json::{json, Value};
use support::{task_record, ControlledStorage};
use tokio::sync::Notify;

/// A one-phase task that runs `run` and completes.
fn one_step<F, Fut>(name: &'static str, run: F) -> Task
where
    F: Fn() -> Fut + Send + Sync + Clone + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    define_task(
        name,
        1,
        |_| Ok(json!({"phase": "run"})),
        |_task, _runtime, _context| async move { Ok(()) },
    )
    .phase("run", move |_task, runtime, context| {
        let run = run.clone();
        async move {
            run().await;
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::completed(&Value::Null)?)) },
                    &context,
                )
                .await
        }
    })
    .build()
}

async fn start(conversation: &Conversation, task: &Task) -> TaskId {
    let task = task.clone();
    conversation
        .commit(
            move |tx| async move {
                tx.create_task(
                    &task,
                    Value::Null,
                    TaskOptions::new(TaskOwnership::Conversation),
                )
                .await
            },
            ctx(),
        )
        .await
        .unwrap()
}

/// Whether a raw Storage read still succeeds, as code of a joined invocation relies on.
async fn storage_open(storage: &Arc<dyn Storage>) -> bool {
    storage.task(TaskId(1), ctx()).await.is_ok()
}

async fn settled<F: std::future::Future>(future: &mut std::pin::Pin<Box<F>>) -> bool {
    tokio::time::timeout(Duration::from_millis(50), future.as_mut())
        .await
        .is_ok()
}

/// Commit a conversation with a `running` task, as a crash leaves it, so open has a reconciliation commit to fail.
async fn seed_running_task(storage: &Arc<dyn Storage>) {
    let conversation = ConversationId(storage.mint_id().await.unwrap());
    let id = TaskId(storage.mint_id().await.unwrap());
    let state = TaskState::Running {
        checkpoint: json!({"phase": "run"}),
    };
    storage
        .commit(
            &[
                StorageWrite::Conversation {
                    value: ConversationRecord {
                        id: conversation,
                        parent: None,
                        owner: None,
                    },
                },
                StorageWrite::Task {
                    value: task_record(id, conversation, "test.seeded", Value::Null, state),
                },
            ],
            ctx(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn closes_without_a_cancelled_caller_context_and_rethrows_the_original_error_when_open_fails()
{
    let storage = ControlledStorage::new();
    let dyn_storage: Arc<dyn Storage> = storage.clone();
    seed_running_task(&dyn_storage).await;
    let setup = setup();
    let held = storage.hold_commits();
    storage.fail_next_commit(Error::msg("disk full"));
    let controller = AbortController::new();
    let context: Context = with_abort_signal(controller.signal(), ctx());
    let opening = {
        let options = HarnessOptions::new(setup.faux.clone(), setup.registry.clone());
        let dyn_storage = dyn_storage.clone();
        tokio::spawn(async move {
            Harness::open(dyn_storage, options, &context)
                .await
                .map(|_| ())
        })
    };
    held.entered().await;
    controller.abort("caller gave up");
    held.release();
    let error = opening.await.unwrap().unwrap_err().to_string();
    assert!(error.contains("disk full"), "{error}");
    assert_eq!(setup.registry.subscription_count(), 0);
    assert!(!storage_open(&dyn_storage).await);
}

#[tokio::test]
async fn rethrows_the_open_error_and_reports_it_once() {
    let storage = ControlledStorage::new();
    let dyn_storage: Arc<dyn Storage> = storage.clone();
    seed_running_task(&dyn_storage).await;
    storage.fail_next_commit(Error::msg("disk full"));
    let setup = setup();
    let reports = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut options = HarnessOptions::new(setup.faux.clone(), setup.registry.clone());
    {
        let reports = reports.clone();
        options.on_report = Some(Arc::new(move |error: &Error| {
            reports.lock().push(error.to_string())
        }));
    }
    let error = Harness::open(dyn_storage, options, ctx())
        .await
        .map(|_| ())
        .unwrap_err()
        .to_string();
    assert!(error.contains("disk full"), "{error}");
    let reports = reports.lock().clone();
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(reports[0].contains("disk full"));
}

struct Stubborn {
    setup: Setup,
    task: Task,
    reached: Arc<Notify>,
    gate: Arc<Notify>,
    read_after_release: Arc<Mutex<Option<bool>>>,
}

fn stubborn(storage: &Arc<dyn Storage>, name: &'static str) -> Stubborn {
    let (reached, gate) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let read_after_release = Arc::new(Mutex::new(None));
    let task = {
        let (reached, gate, read, storage) = (
            reached.clone(),
            gate.clone(),
            read_after_release.clone(),
            storage.clone(),
        );
        one_step(name, move || {
            let (reached, gate, read, storage) =
                (reached.clone(), gate.clone(), read.clone(), storage.clone());
            async move {
                reached.notify_one();
                gate.notified().await;
                *read.lock() = Some(storage_open(&storage).await);
            }
        })
    };
    let setup = setup();
    install(
        &setup.registry,
        Extension::new("stubborn").with_task(task.clone()),
    );
    Stubborn {
        setup,
        task,
        reached,
        gate,
        read_after_release,
    }
}

#[tokio::test]
async fn joins_a_task_handler_that_ignores_its_signal_before_closing_storage() {
    let storage: Arc<dyn Storage> = Arc::new(MemoryStorage::new());
    let stub = stubborn(&storage, "test.close-stubborn");
    let harness = open(storage.clone(), &stub.setup).await;
    start(&harness.root(None, ctx()).await.unwrap(), &stub.task).await;
    harness.resume().unwrap();
    stub.reached.notified().await;
    let mut closing = Box::pin({
        let harness = harness.clone();
        async move { harness.close(ctx()).await }
    });
    assert!(!settled(&mut closing).await);
    assert!(storage_open(&storage).await);
    stub.gate.notify_one();
    closing.await.unwrap();
    assert_eq!(*stub.read_after_release.lock(), Some(true));
    assert!(!storage_open(&storage).await);
}

#[tokio::test]
async fn keeps_shutting_down_after_a_cancelled_close_and_a_second_close_awaits_the_same_shutdown() {
    let storage: Arc<dyn Storage> = Arc::new(MemoryStorage::new());
    let stub = stubborn(&storage, "test.close-cancelled");
    let harness = open(storage.clone(), &stub.setup).await;
    start(&harness.root(None, ctx()).await.unwrap(), &stub.task).await;
    harness.resume().unwrap();
    stub.reached.notified().await;
    let controller = AbortController::new();
    let cancelled_context = with_abort_signal(controller.signal(), ctx());
    let cancelled = {
        let harness = harness.clone();
        tokio::spawn(async move { harness.close(&cancelled_context).await })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    controller.abort("stop waiting");
    let error = cancelled.await.unwrap().unwrap_err().to_string();
    assert!(error.contains("stop waiting"), "{error}");
    // Admission stays sealed and the invocation still holds Storage open.
    let rejected = harness
        .commit(|_| async { Ok(()) }, ctx())
        .await
        .unwrap_err()
        .to_string();
    assert!(rejected.contains("closed"), "{rejected}");
    assert!(storage_open(&storage).await);
    let mut second = Box::pin({
        let harness = harness.clone();
        async move { harness.close(ctx()).await }
    });
    assert!(!settled(&mut second).await);
    stub.gate.notify_one();
    second.await.unwrap();
    assert!(!storage_open(&storage).await);
}

#[tokio::test]
async fn settles_durably_a_commit_whose_committer_was_cancelled_while_it_was_in_storage() {
    let storage = ControlledStorage::new();
    let setup = setup();
    let harness = open(storage.clone(), &setup).await;
    let root = harness.root(None, ctx()).await.unwrap();
    let held = storage.hold_commits();
    let controller = AbortController::new();
    let committer_context = with_abort_signal(controller.signal(), ctx());
    let id = root.id;
    let committing = {
        let root = root.clone();
        tokio::spawn(async move {
            root.commit(
                move |tx| async move { Ok(tx.append_entry(id, EntryDraft::new("note")).await?.id) },
                &committer_context,
            )
            .await
        })
    };
    held.entered().await;
    controller.abort("committer gave up");
    held.release();
    let entry = committing.await.unwrap().unwrap();
    let ids: Vec<_> = all_entries(&root)
        .await
        .into_iter()
        .map(|entry| entry.id)
        .collect();
    assert_eq!(ids, [entry]);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn lets_a_new_harness_open_the_same_storage_once_close_resolved_and_no_old_invocation_code_runs(
) {
    let memory = Arc::new(MemoryStorage::new());
    let storage: Arc<dyn Storage> = memory.clone();
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let generation = Arc::new(std::sync::atomic::AtomicUsize::new(1));
    let gate = Arc::new(Notify::new());
    let task = {
        let (log, generation, gate) = (log.clone(), generation.clone(), gate.clone());
        one_step("test.generations", move || {
            let (log, generation, gate) = (log.clone(), generation.clone(), gate.clone());
            async move {
                let mine = generation.load(std::sync::atomic::Ordering::SeqCst);
                log.lock().push(format!("start {mine}"));
                if mine == 1 {
                    gate.notified().await;
                }
                log.lock().push(format!("end {mine}"));
            }
        })
    };
    let first = setup();
    install(
        &first.registry,
        Extension::new("generations").with_task(task.clone()),
    );
    let harness = open(storage.clone(), &first).await;
    let id = start(&harness.root(None, ctx()).await.unwrap(), &task).await;
    harness.resume().unwrap();
    wait_for(|| {
        let log = log.clone();
        async move { log.lock().len() == 1 }
    })
    .await;
    let mut closing = Box::pin({
        let (harness, log) = (harness.clone(), log.clone());
        async move {
            harness.close(ctx()).await.unwrap();
            log.lock().push("closed".to_owned());
        }
    });
    assert!(!settled(&mut closing).await);
    gate.notify_one();
    closing.await;
    assert_eq!(*log.lock(), ["start 1", "end 1", "closed"]);
    generation.store(2, std::sync::atomic::Ordering::SeqCst);
    memory.reopen();
    let second = setup();
    install(
        &second.registry,
        Extension::new("generations").with_task(task),
    );
    let harness = open(storage, &second).await;
    harness.resume().unwrap();
    harness.wait_for_task(id, ctx()).await.unwrap();
    assert_eq!(
        *log.lock(),
        ["start 1", "end 1", "closed", "start 2", "end 2"]
    );
    harness.close(ctx()).await.unwrap();
}
