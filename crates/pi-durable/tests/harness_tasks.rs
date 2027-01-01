//! Port of the core cases of `test/harness-tasks.test.ts`, `test/harness-tasks-recovery.test.ts`,
//! `test/harness-compaction.test.ts`, `test/harness-inspect.test.ts` and the usage ledger.

mod harness_support;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use harness_support::*;
use pi_durable::harness::{define_task, Extension, NextTaskState, SubmissionDraft, Task};
use pi_durable::storage::MemoryStorage;
use pi_durable::types::{JoinPolicy, TaskOptions, TaskOutcome, TaskOwnership, TaskState};
use serde_json::json;

fn instant_task(name: &str) -> Task {
    define_task(
        name,
        1,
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
    .phase("run", |_task, runtime, context| async move {
        runtime
            .commit(
                |_, _| async { Ok(Some(NextTaskState::completed(&json!({"n": 1}))?)) },
                &context,
            )
            .await
    })
    .build()
}

#[tokio::test]
async fn runs_a_custom_task_to_completion() {
    let setup = setup();
    let task = instant_task("test.instant");
    install(
        &setup.registry,
        Extension::new("tasks").with_task(task.clone()),
    );
    let (harness, root) = open_chat(memory(), &setup).await;
    let id = root
        .commit(
            {
                let task = task.clone();
                move |tx| async move {
                    tx.create_task(
                        &task,
                        json!({}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await
                }
            },
            ctx(),
        )
        .await
        .unwrap();
    let settled = harness.wait_for_task(id, ctx()).await.unwrap();
    assert_eq!(
        settled.state,
        TaskState::Terminal {
            outcome: TaskOutcome::Completed {
                result: json!({"n": 1})
            }
        }
    );
    root.wait_for_idle(ctx()).await.unwrap();
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn a_parent_waits_for_its_child_and_reads_its_outcome() {
    let setup = setup();
    let child = instant_task("test.child");
    let parent = define_task(
        "test.parent",
        1,
        |_| Ok(json!({"phase": "start"})),
        |_task, runtime, context| async move {
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::aborted(None))) },
                    &context,
                )
                .await
        },
    )
    .phase("start", {
        let child = child.clone();
        move |task, runtime, context| {
            let child = child.clone();
            async move {
                let parent_id = task.id;
                runtime
                    .commit(
                        move |tx, _| async move {
                            let id = tx
                                .create_task(
                                    &child,
                                    json!({}),
                                    TaskOptions::new(TaskOwnership::Task(parent_id)),
                                )
                                .await?;
                            Ok(Some(NextTaskState::waiting(
                                &json!({"phase": "join", "child": id}),
                                vec![id],
                                JoinPolicy::AllSettled,
                            )?))
                        },
                        &context,
                    )
                    .await
            }
        }
    })
    .phase("join", |task, runtime, context| async move {
        let child: pi_durable::ids::TaskId =
            serde_json::from_value(task_checkpoint(&task)["child"].clone())?;
        let outcomes = runtime.outcomes(&[child], &context).await?;
        let result = match &outcomes[0] {
            TaskOutcome::Completed { result } => result.clone(),
            other => json!({"unexpected": format!("{other:?}")}),
        };
        runtime
            .commit(
                move |_, _| async move { Ok(Some(NextTaskState::completed(&result)?)) },
                &context,
            )
            .await
    })
    .build();
    install(
        &setup.registry,
        Extension::new("tasks")
            .with_task(child)
            .with_task(parent.clone()),
    );
    let (harness, root) = open_chat(memory(), &setup).await;
    let id = root
        .commit(
            move |tx| async move {
                tx.create_task(
                    &parent,
                    json!({}),
                    TaskOptions::new(TaskOwnership::Conversation),
                )
                .await
            },
            ctx(),
        )
        .await
        .unwrap();
    let settled = harness.wait_for_task(id, ctx()).await.unwrap();
    assert_eq!(
        settled.state,
        TaskState::Terminal {
            outcome: TaskOutcome::Completed {
                result: json!({"n": 1})
            }
        }
    );
    harness.close(ctx()).await.unwrap();
}

fn task_checkpoint(task: &pi_durable::types::TaskRecord) -> serde_json::Value {
    pi_durable::harness::task::checkpoint_of(task).clone()
}

#[tokio::test]
async fn abort_task_runs_the_abort_protocol() {
    let setup = setup();
    let reached = Arc::new(tokio::sync::Notify::new());
    let hang = define_task(
        "test.hang",
        1,
        |_| Ok(json!({"phase": "run"})),
        |_task, runtime, context| async move {
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::aborted(Some("stopped".into())))) },
                    &context,
                )
                .await
        },
    )
    .phase("run", {
        let reached = reached.clone();
        move |_task, runtime, _context| {
            let reached = reached.clone();
            async move {
                reached.notify_one();
                runtime.signal().wait().await;
                Err(pi_durable::Error::msg("signalled"))
            }
        }
    })
    .build();
    install(
        &setup.registry,
        Extension::new("tasks").with_task(hang.clone()),
    );
    let (harness, root) = open_chat(memory(), &setup).await;
    let id = root
        .commit(
            move |tx| async move {
                tx.create_task(
                    &hang,
                    json!({}),
                    TaskOptions::new(TaskOwnership::Conversation),
                )
                .await
            },
            ctx(),
        )
        .await
        .unwrap();
    harness.resume().unwrap();
    reached.notified().await;
    harness.abort_task(id, ctx()).await.unwrap();
    let settled = harness.wait_for_task(id, ctx()).await.unwrap();
    assert_eq!(
        settled.state,
        TaskState::Terminal {
            outcome: TaskOutcome::Aborted {
                reason: Some("stopped".into()),
                result: None
            }
        }
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn an_interrupted_running_task_reruns_after_reopen() {
    let setup = setup();
    let first_run = Arc::new(AtomicBool::new(true));
    let reached = Arc::new(tokio::sync::Notify::new());
    let runs = Arc::new(AtomicUsize::new(0));
    let task = define_task(
        "test.recover",
        1,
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
    .phase("run", {
        let (first_run, reached, runs) = (first_run.clone(), reached.clone(), runs.clone());
        move |_task, runtime, context| {
            let (first_run, reached, runs) = (first_run.clone(), reached.clone(), runs.clone());
            async move {
                runs.fetch_add(1, Ordering::SeqCst);
                if first_run.swap(false, Ordering::SeqCst) {
                    reached.notify_one();
                    runtime.signal().wait().await;
                    return Err(pi_durable::Error::msg("interrupted by close"));
                }
                runtime
                    .commit(
                        |_, _| async { Ok(Some(NextTaskState::completed(&json!({"ok": true}))?)) },
                        &context,
                    )
                    .await
            }
        }
    })
    .build();
    install(
        &setup.registry,
        Extension::new("tasks").with_task(task.clone()),
    );
    let storage = Arc::new(MemoryStorage::new());
    let (harness, root) = open_chat(storage.clone(), &setup).await;
    let id = root
        .commit(
            {
                let task = task.clone();
                move |tx| async move {
                    tx.create_task(
                        &task,
                        json!({}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await
                }
            },
            ctx(),
        )
        .await
        .unwrap();
    harness.resume().unwrap();
    reached.notified().await;
    harness.close(ctx()).await.unwrap();
    storage.reopen();
    let reopened = open(storage.clone(), &setup).await;
    let settled = reopened.wait_for_task(id, ctx()).await.unwrap();
    assert_eq!(
        settled.state,
        TaskState::Terminal {
            outcome: TaskOutcome::Completed {
                result: json!({"ok": true})
            }
        }
    );
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    reopened.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn compacts_a_conversation_and_places_the_summary() {
    let setup = setup();
    setup.settings.lock().compaction.keep_recent_tokens = Some(1);
    setup.faux.respond([
        assistant("first answer"),
        assistant("second answer"),
        assistant("## Goal\nsummary body"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    root.submit(SubmissionDraft::input("one"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    root.submit(SubmissionDraft::input("two"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let task_id = root.compact(None, ctx()).await.unwrap();
    let settled = harness.wait_for_task(task_id, ctx()).await.unwrap();
    assert!(matches!(
        settled.state,
        TaskState::Terminal {
            outcome: TaskOutcome::Completed { .. }
        }
    ));
    root.wait_for_idle(ctx()).await.unwrap();
    let entries = all_entries(&root).await;
    let summary = entries
        .iter()
        .find(|entry| entry.kind == "pi.compaction")
        .expect("summary entry");
    assert!(text_of(&summary.model.as_ref().unwrap()[0]).contains("summary body"));
    let view = root.context(ctx(), None).await.unwrap();
    let described: Vec<String> = view.messages.iter().map(describe).collect();
    assert!(
        described[0].starts_with("user:The conversation history before this point was compacted"),
        "{described:?}"
    );
    assert!(described.len() < 5, "{described:?}");
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn sums_usage_and_inspects_live_work() {
    let setup = setup();
    let reached = Arc::new(tokio::sync::Notify::new());
    setup.faux.respond([assistant("a"), assistant("b")]);
    setup.faux.push(Step::Hang(reached.clone()));
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    root.submit(SubmissionDraft::input("one"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    root.submit(SubmissionDraft::input("two"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let usage = harness.usage(ctx()).await.unwrap();
    assert_eq!(usage.models["faux/faux"]["input"], 20);
    assert_eq!(usage.models["faux/faux"]["output"], 10);

    let hung = root
        .submit(SubmissionDraft::input("three"), ctx())
        .await
        .unwrap();
    reached.notified().await;
    let inspection = harness.inspect(ctx()).await.unwrap();
    assert_eq!(inspection.tasks.len(), 1);
    assert_eq!(inspection.tasks[0].record.kind, "pi.generation");
    assert_eq!(inspection.submissions.len(), 1);
    root.abort(ctx(), Default::default()).await.unwrap();
    hung.wait(ctx()).await.unwrap();
    assert!(harness.inspect(ctx()).await.unwrap().tasks.is_empty());
    harness.close(ctx()).await.unwrap();
}
