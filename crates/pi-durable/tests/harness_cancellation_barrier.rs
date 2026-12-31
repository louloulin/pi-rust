//! Port of `test/harness-cancellation-barrier.test.ts`: work below a cancelled owner, restart versus request marks.
//! All four cases are ported. Reopens use `MemoryStorage::reopen` through `ControlledStorage`.

mod harness_boundary_support;
mod harness_support;
mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use harness_boundary_support::*;
use harness_support::{ctx, install, memory, open, setup, wait_for};
use parking_lot::Mutex;
use pi_durable::harness::{define_task, Extension, NextTaskState, Task, TaskInspectionState};
use pi_durable::ids::TaskId;
use pi_durable::session::{create_session, SessionOptions};
use pi_durable::types::{
    ConversationOwnership, JoinPolicy, StorageWrite, TaskAbortReason, TaskOptions, TaskOutcome,
    TaskOutcomeError, TaskOwnership, TaskState, TaskStatus,
};
use pi_durable::Error;
use serde_json::{json, Value};
use support::flush;

/// Runs until aborted; its abort handler ends it `aborted`.
fn dormant(name: &str) -> Task {
    define_task(
        name,
        1,
        |_| Ok(json!({"phase": "work"})),
        |_task, runtime, context| async move {
            runtime
                .commit(|_, _| async { Ok(Some(aborted_next(None))) }, &context)
                .await
        },
    )
    .phase("work", |_task, runtime, _context| async move {
        runtime.signal().wait().await;
        Err(Error::msg("aborted"))
    })
    .build()
}

/// Holds every commit that abort-marks `target`, while set, until released.
struct HoldMarks {
    target: Mutex<Option<TaskId>>,
    held: tokio::sync::Notify,
    released: tokio::sync::watch::Sender<bool>,
}

#[async_trait]
impl Hooks for HoldMarks {
    async fn commit(&self, writes: &[StorageWrite]) -> pi_durable::Result<()> {
        let target = *self.target.lock();
        let marks = writes.iter().any(|write| match write {
            StorageWrite::Task { value } => Some(value.id) == target && value.abort_requested,
            _ => false,
        });
        if marks {
            self.held.notify_one();
            let mut receiver = self.released.subscribe();
            let _ = receiver.wait_for(|released| *released).await;
        }
        Ok(())
    }
}

#[tokio::test]
async fn does_not_start_its_next_phase_while_the_cascade_that_marks_it_has_not_committed() {
    let hooks = Arc::new(HoldMarks {
        target: Mutex::new(None),
        held: tokio::sync::Notify::new(),
        released: tokio::sync::watch::channel(false).0,
    });
    let storage = HookStorage::new(hooks.clone());
    let entered = Arc::new(tokio::sync::Notify::new());
    let advance = Gates::<()>::new();
    let ran_next = Arc::new(AtomicBool::new(false));
    let child_task = {
        let (entered, advance, ran_next) = (entered.clone(), advance.clone(), ran_next.clone());
        define_task(
            "test.child",
            1,
            |_| Ok(json!({"phase": "first"})),
            |_task, runtime, context| async move {
                runtime
                    .commit(|_, _| async { Ok(Some(aborted_next(None))) }, &context)
                    .await
            },
        )
        .phase("first", move |_task, runtime, context| {
            let (entered, advance) = (entered.clone(), advance.clone());
            async move {
                entered.notify_one();
                advance.wait("advance").await;
                runtime
                    .commit(
                        |_, _| async {
                            Ok(Some(NextTaskState::running(&json!({"phase": "next"}))?))
                        },
                        &context,
                    )
                    .await
            }
        })
        .phase("next", move |_task, runtime, _context| {
            let ran_next = ran_next.clone();
            async move {
                ran_next.store(true, Ordering::SeqCst);
                runtime.signal().wait().await;
                Err(Error::msg("aborted"))
            }
        })
        .build()
    };
    let parent_task = dormant("test.dormant");
    let setup = setup();
    install(
        &setup.registry,
        Extension::new("tasks")
            .with_task(parent_task.clone())
            .with_task(child_task.clone()),
    );
    let harness = open(storage, &setup).await;
    let root = harness.root(None, ctx()).await.unwrap();
    let parent = root
        .commit(
            {
                let parent_task = parent_task.clone();
                move |tx| async move {
                    tx.create_task(
                        &parent_task,
                        Value::Null,
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await
                }
            },
            ctx(),
        )
        .await
        .unwrap();
    let child = root
        .commit(
            move |tx| async move {
                tx.create_task(
                    &child_task,
                    Value::Null,
                    TaskOptions::new(TaskOwnership::Task(parent)),
                )
                .await
            },
            ctx(),
        )
        .await
        .unwrap();
    *hooks.target.lock() = Some(child);
    harness.resume().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .expect("child entered");
    let aborting = {
        let harness = harness.clone();
        spawn(async move { harness.abort_task(parent, ctx()).await })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), hooks.held.notified())
        .await
        .expect("mark held");
    // The parent's request is durable, the cascade's mark of the child is not: its phase must not advance.
    advance.open("advance", ());
    for _ in 0..5 {
        flush().await;
    }
    assert!(!ran_next.load(Ordering::SeqCst));
    hooks.released.send_replace(true);
    assert_eq!(
        outcome_status(&harness.wait_for_task(child, ctx()).await.unwrap()),
        "aborted"
    );
    join(aborting).await.unwrap();
    assert!(!ran_next.load(Ordering::SeqCst));
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn lets_a_fail_fast_request_in_the_same_pass_override_a_restart_mark() {
    let storage = memory();
    let dormant_task = dormant("test.dormant");
    let session = create_session(storage.clone(), SessionOptions::default());
    let (parent, failed, child) = {
        let dormant_task = dormant_task.clone();
        session
            .commit(
                move |tx| async move {
                    let conversation = tx
                        .create_conversation(ConversationOwnership::Ownerless)
                        .await?;
                    let mut options = TaskOptions::new(TaskOwnership::Conversation);
                    options.conversation_id = Some(conversation.id);
                    let parent = tx.create_task(&dormant_task, Value::Null, options).await?;
                    let failed = tx
                        .create_task(
                            &dormant_task,
                            Value::Null,
                            TaskOptions::new(TaskOwnership::Task(parent)),
                        )
                        .await?;
                    let child = tx
                        .create_task(
                            &dormant_task,
                            Value::Null,
                            TaskOptions::new(TaskOwnership::Task(parent)),
                        )
                        .await?;
                    Ok((parent, failed, child))
                },
                ctx(),
            )
            .await
            .unwrap()
    };
    // A restart-abandoned owner that waits failFast on a failed child and a live one.
    session
        .commit(
            move |tx| async move {
                let owner = tx.task(parent).await?.expect("parent");
                let failed_record = tx.task(failed).await?.expect("failed");
                let mut waiting = with_abort(owner, true, Some(TaskAbortReason::Restart));
                waiting.state = TaskState::Waiting {
                    checkpoint: json!({"phase": "work"}),
                    on: vec![failed, child],
                    policy: JoinPolicy::FailFast,
                };
                let mut ended = failed_record;
                ended.state = TaskState::Terminal {
                    outcome: TaskOutcome::Failed {
                        error: TaskOutcomeError {
                            message: "failed".into(),
                            detail: None,
                        },
                        result: None,
                    },
                };
                tx.set_task(waiting)?;
                tx.set_task(ended)
            },
            ctx(),
        )
        .await
        .unwrap();
    session.close(ctx()).await.unwrap();
    storage.reopen();
    // The child's definition is missing: a restart mark would keep it waiting, a request orphans it.
    let setup = setup();
    let harness = open(storage, &setup).await;
    harness.resume().unwrap();
    let settled = harness.wait_for_task(child, ctx()).await.unwrap();
    assert_eq!(
        outcome_of(&settled),
        TaskOutcome::Orphaned {
            reason: "missing_task".into()
        }
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn upgrades_restart_marks_down_the_tree_when_an_abort_is_requested_above_them() {
    let storage = memory();
    let dormant_task = dormant("test.dormant");
    let missing = dormant("test.missing");
    let session = create_session(storage.clone(), SessionOptions::default());
    let (top, middle, leaf) = {
        let (dormant_task, missing) = (dormant_task.clone(), missing.clone());
        session
            .commit(
                move |tx| async move {
                    let conversation = tx
                        .create_conversation(ConversationOwnership::Ownerless)
                        .await?;
                    let mut options = TaskOptions::new(TaskOwnership::Conversation);
                    options.conversation_id = Some(conversation.id);
                    let top = tx.create_task(&dormant_task, Value::Null, options).await?;
                    let mut middle_options = TaskOptions::new(TaskOwnership::Task(top));
                    middle_options.abandon_on_restart = Some(true);
                    let middle = tx
                        .create_task(&dormant_task, Value::Null, middle_options)
                        .await?;
                    let leaf = tx
                        .create_task(
                            &missing,
                            Value::Null,
                            TaskOptions::new(TaskOwnership::Task(middle)),
                        )
                        .await?;
                    Ok((top, middle, leaf))
                },
                ctx(),
            )
            .await
            .unwrap()
    };
    session.close(ctx()).await.unwrap();
    storage.reopen();
    // Only Dormant is registered: the leaf waits for its definition under the restart cascade.
    let setup = setup();
    install(
        &setup.registry,
        Extension::new("tasks").with_task(dormant_task),
    );
    let harness = open(storage, &setup).await;
    harness.resume().unwrap();
    {
        let harness = harness.clone();
        wait_for(|| {
            let harness = harness.clone();
            async move {
                harness
                    .get_task(leaf, ctx())
                    .await
                    .unwrap()
                    .is_some_and(|record| record.abort_reason == Some(TaskAbortReason::Restart))
            }
        })
        .await;
    }
    {
        let harness = harness.clone();
        wait_for(|| {
            let harness = harness.clone();
            async move {
                let inspected = harness.inspect(ctx()).await.unwrap();
                inspected
                    .tasks
                    .iter()
                    .find(|task| task.record.id == leaf)
                    .is_some_and(|task| matches!(task.state, TaskInspectionState::Blocked { .. }))
            }
        })
        .await;
    }
    assert_ne!(
        harness
            .get_task(leaf, ctx())
            .await
            .unwrap()
            .unwrap()
            .state
            .status(),
        TaskStatus::Terminal
    );
    // A request on the top task reaches the leaf two levels down, which is then orphaned.
    harness.abort_task(top, ctx()).await.unwrap();
    for (id, expected) in [(leaf, "orphaned"), (middle, "aborted"), (top, "aborted")] {
        assert_eq!(
            outcome_status(&harness.wait_for_task(id, ctx()).await.unwrap()),
            expected
        );
    }
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn marks_a_flagged_task_that_holds_its_outcome_aborting_its_owned_work_and_keeps_the_outcome()
{
    let storage = memory();
    let dormant_task = dormant("test.dormant");
    let session = create_session(storage.clone(), SessionOptions::default());
    let (holder, child) = {
        let dormant_task = dormant_task.clone();
        session
            .commit(
                move |tx| async move {
                    let conversation = tx
                        .create_conversation(ConversationOwnership::Ownerless)
                        .await?;
                    let mut options = TaskOptions::new(TaskOwnership::Conversation);
                    options.conversation_id = Some(conversation.id);
                    options.abandon_on_restart = Some(true);
                    let holder = tx.create_task(&dormant_task, Value::Null, options).await?;
                    let child = tx
                        .create_task(
                            &dormant_task,
                            Value::Null,
                            TaskOptions::new(TaskOwnership::Task(holder)),
                        )
                        .await?;
                    Ok((holder, child))
                },
                ctx(),
            )
            .await
            .unwrap()
    };
    session
        .commit(
            move |tx| async move {
                let mut record = tx.task(holder).await?.expect("holder");
                record.state = TaskState::Completing {
                    outcome: TaskOutcome::Completed {
                        result: Value::Null,
                    },
                };
                tx.set_task(record)
            },
            ctx(),
        )
        .await
        .unwrap();
    session.close(ctx()).await.unwrap();
    storage.reopen();
    let setup = setup();
    install(
        &setup.registry,
        Extension::new("tasks").with_task(dormant_task),
    );
    let harness = open(storage, &setup).await;
    harness.resume().unwrap();
    assert_eq!(
        outcome_status(&harness.wait_for_task(child, ctx()).await.unwrap()),
        "aborted"
    );
    let settled = harness.wait_for_task(holder, ctx()).await.unwrap();
    assert_eq!(settled.abort_reason, Some(TaskAbortReason::Restart));
    assert_eq!(
        outcome_of(&settled),
        TaskOutcome::Completed {
            result: Value::Null
        }
    );
    harness.close(ctx()).await.unwrap();
}
