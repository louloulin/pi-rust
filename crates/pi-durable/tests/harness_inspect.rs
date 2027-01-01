//! Port of `test/harness-inspect.test.ts`. Both cases are ported; no TS case is dropped. Differences: a blocked
//! migration's `error` is the message string (`TaskInspectionState::Blocked { error: Option<String> }`), and the
//! gate is a `tokio::sync::watch` channel instead of a promise.

mod harness_support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use harness_support::*;
use parking_lot::Mutex;
use pi_durable::harness::{
    define_task, BlockedReason, Extension, NextTaskState, Scheduling, SubmissionDraft, Task,
    TaskInspection, TaskInspectionState,
};
use pi_durable::ids::TaskId;
use pi_durable::storage::MemoryStorage;
use pi_durable::types::{JoinPolicy, TaskOptions, TaskOwnership};
use pi_durable::Error;
use serde_json::{json, Value};

type Migrate = Arc<dyn Fn() -> pi_durable::Result<()> + Send + Sync>;

/// A one-phase task that completes once `gate` opens; `migrate` runs when an older stored version migrates.
fn task(
    name: &str,
    version: u32,
    gate: Option<tokio::sync::watch::Receiver<bool>>,
    migrate: Option<Migrate>,
) -> Task {
    let mut builder = define_task(
        name,
        version,
        |_| Ok(json!({"phase": "run"})),
        |_task, runtime, context| async move {
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::aborted(None))) },
                    &context,
                )
                .await
        },
    )
    .phase("run", move |_task, runtime, context| {
        let gate = gate.clone();
        async move {
            if let Some(mut gate) = gate {
                let _ = gate.wait_for(|open| *open).await;
            }
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::completed(&Value::Null)?)) },
                    &context,
                )
                .await
        }
    });
    if let Some(migrate) = migrate {
        builder = builder.migrate(move |_, _, _| {
            migrate()?;
            Ok((Value::Null, json!({"phase": "run"})))
        });
    }
    builder.build()
}

fn state_of(tasks: &[TaskInspection], id: TaskId) -> Option<TaskInspectionState> {
    tasks
        .iter()
        .find(|entry| entry.record.id == id)
        .map(|entry| entry.state.clone())
}

fn ids_of(tasks: &[TaskInspection]) -> Vec<TaskId> {
    tasks.iter().map(|entry| entry.record.id).collect()
}

#[tokio::test]
async fn derives_every_live_tasks_state_without_running_task_code() {
    let (open_gate, gate_rx) = tokio::sync::watch::channel(false);
    let gate_task = task("test.gate", 1, Some(gate_rx), None);
    let gate_id: Arc<Mutex<Option<TaskId>>> = Arc::new(Mutex::new(None));
    let dependent = {
        let gate_id = gate_id.clone();
        define_task(
            "test.dependent",
            1,
            |_| Ok(json!({"phase": "wait"})),
            |_task, runtime, context| async move {
                runtime
                    .commit(
                        |_, _| async { Ok(Some(NextTaskState::aborted(None))) },
                        &context,
                    )
                    .await
            },
        )
        .phase("wait", move |_task, runtime, context| {
            let gate_id = gate_id.clone();
            async move {
                let on = vec![gate_id.lock().expect("gate id")];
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
            }
        })
        .phase("done", |_task, runtime, context| async move {
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::completed(&Value::Null)?)) },
                    &context,
                )
                .await
        })
        .build()
    };
    let migrations = Arc::new(AtomicUsize::new(0));
    let counting: Migrate = {
        let migrations = migrations.clone();
        Arc::new(move || {
            migrations.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    };
    let failing: Migrate = Arc::new(|| Err(Error::msg("cannot migrate")));
    let setup = setup();
    install(
        &setup.registry,
        Extension::new("tasks")
            .with_task(gate_task.clone())
            .with_task(dependent.clone())
            .with_task(task("test.migrating", 2, None, Some(counting)))
            .with_task(task("test.no-migration", 2, None, None))
            .with_task(task("test.failing", 2, None, Some(failing)))
            .with_task(task("test.too-old", 1, None, None)),
    );
    let harness = open(Arc::new(MemoryStorage::new()), &setup).await;
    let root = harness.root(None, ctx()).await.unwrap();
    let ids: Vec<TaskId> = root
        .commit(
            {
                let gate_id = gate_id.clone();
                move |tx| async move {
                    let own = || TaskOptions::new(TaskOwnership::Conversation);
                    let gate = tx.create_task(&gate_task, Value::Null, own()).await?;
                    *gate_id.lock() = Some(gate);
                    let mut ids = vec![gate, tx.create_task(&dependent, Value::Null, own()).await?];
                    // Stored by definitions other than the registered ones.
                    for (name, version) in [
                        ("test.migrating", 1),
                        ("test.no-migration", 1),
                        ("test.failing", 1),
                        ("test.too-old", 2),
                        ("test.missing", 1),
                    ] {
                        ids.push(
                            tx.create_task(&task(name, version, None, None), Value::Null, own())
                                .await?,
                        );
                    }
                    Ok(ids)
                }
            },
            ctx(),
        )
        .await
        .unwrap();
    let [gate, dependent, migrating, no_migration, failing, too_old, missing] = ids[..] else {
        panic!("ids")
    };

    let paused = harness.inspect(ctx()).await.unwrap();
    assert_eq!(paused.scheduling, Scheduling::Paused);
    assert_eq!(ids_of(&paused.tasks), ids);
    assert_eq!(
        state_of(&paused.tasks, gate),
        Some(TaskInspectionState::Ready { migrates: false })
    );
    assert_eq!(
        state_of(&paused.tasks, dependent),
        Some(TaskInspectionState::Ready { migrates: false })
    );
    assert_eq!(
        state_of(&paused.tasks, migrating),
        Some(TaskInspectionState::Ready { migrates: true })
    );
    // A migration that was never tried is not run to find out.
    assert_eq!(
        state_of(&paused.tasks, failing),
        Some(TaskInspectionState::Ready { migrates: true })
    );
    match state_of(&paused.tasks, no_migration) {
        Some(TaskInspectionState::Blocked {
            reason: BlockedReason::MigrationFailed,
            error: Some(error),
        }) => {
            assert!(
                error.contains("Task test.no-migration version 2 has no migration from 1"),
                "{error}"
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(
        state_of(&paused.tasks, too_old),
        Some(TaskInspectionState::Blocked {
            reason: BlockedReason::TaskTooOld,
            error: None
        })
    );
    assert_eq!(
        state_of(&paused.tasks, missing),
        Some(TaskInspectionState::Blocked {
            reason: BlockedReason::MissingTask,
            error: None
        })
    );
    assert_eq!(migrations.load(Ordering::SeqCst), 0);
    assert_eq!(
        harness.inspect(ctx()).await.unwrap().scheduling,
        Scheduling::Paused
    );

    harness.resume().unwrap();
    wait_for(|| async { migrations.load(Ordering::SeqCst) == 1 }).await;
    harness.wait_for_task(migrating, ctx()).await.unwrap();
    let mut running = harness.inspect(ctx()).await.unwrap();
    for _ in 0..1000 {
        running = harness.inspect(ctx()).await.unwrap();
        if state_of(&running.tasks, gate) == Some(TaskInspectionState::Running)
            && matches!(
                state_of(&running.tasks, dependent),
                Some(TaskInspectionState::Waiting { .. })
            )
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(
        state_of(&running.tasks, dependent),
        Some(TaskInspectionState::Waiting { on: vec![gate] })
    );
    assert_eq!(running.scheduling, Scheduling::Running);
    assert_eq!(
        state_of(&running.tasks, gate),
        Some(TaskInspectionState::Running)
    );
    assert_eq!(state_of(&running.tasks, migrating), None);
    match state_of(&running.tasks, failing) {
        Some(TaskInspectionState::Blocked {
            reason: BlockedReason::MigrationFailed,
            error: Some(error),
        }) => {
            assert!(error.contains("cannot migrate"), "{error}");
        }
        other => panic!("unexpected {other:?}"),
    }

    open_gate.send(true).unwrap();
    harness.wait_for_task(dependent, ctx()).await.unwrap();
    let settled = harness.inspect(ctx()).await.unwrap();
    assert_eq!(
        ids_of(&settled.tasks),
        vec![no_migration, failing, too_old, missing]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn lists_unsettled_submissions() {
    let setup = setup();
    let reached = Arc::new(tokio::sync::Notify::new());
    setup.faux.push(Step::Hang(reached.clone()));
    let (harness, root) = open_chat(memory(), &setup).await;
    let other = harness
        .create_conversation(
            pi_durable::harness::ConversationCreateOptions::new(
                pi_durable::types::ConversationOwnership::Ownerless,
            ),
            ctx(),
        )
        .await
        .unwrap();
    harness.resume().unwrap();
    other
        .submit(
            SubmissionDraft::write(pi_durable::types::EntryDraft::new("note")),
            ctx(),
        )
        .await
        .unwrap();
    let input = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap();
    reached.notified().await;

    let inspection = harness.inspect(ctx()).await.unwrap();
    assert_eq!(
        inspection.submissions,
        vec![input.status(ctx()).await.unwrap()]
    );
    assert_eq!(
        inspection
            .tasks
            .iter()
            .map(|entry| (entry.record.kind.clone(), entry.state.clone()))
            .collect::<Vec<_>>(),
        vec![("pi.generation".to_owned(), TaskInspectionState::Running)]
    );
    root.abort(ctx(), Default::default()).await.unwrap();
    harness.close(ctx()).await.unwrap();
}
