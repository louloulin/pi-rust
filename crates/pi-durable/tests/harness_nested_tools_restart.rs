//! Port of `test/harness-nested-tools-restart.test.ts`. Reopen cases run over `SqliteStorage` on a temporary file.
//!
//! Differences from the TS file:
//! - `Promise.all` of two nested calls is `futures::try_join!`; a call the caller never awaits is `detach()`.
//! - `TaskAbortReason` values are compared through their JSON spelling (`"restart"`).
//! - The two nested tasks of the first case are found by the called tool's name, not by their position.
//!
//! Dropped cases: none.

mod harness_more_support;
mod harness_nested_support;
mod harness_support;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use harness_more_support::*;
use harness_nested_support::*;
use harness_support::*;
use parking_lot::Mutex;
use pi_durable::harness::live::LiveState;
use pi_durable::harness::tool::ExecuteToolOptions;
use pi_durable::harness::types::NestedToolExecutionResult;
use pi_durable::harness::{
    define_task, Conversation, Extension, Harness, HarnessOptions, NextTaskState, Replay,
    SubmissionDraft, Task, TaskInspectionState, ToolExecutionResult,
};
use pi_durable::harness::{AgentChange, Change, ModelRef, Scheduling};
use pi_durable::ids::TaskId;
use pi_durable::session::Tx;
use pi_durable::storage::sqlite::{open_sqlite_storage, NodeSqliteStorageOptions};
use pi_durable::types::{
    CommitChange, ConversationOwnership, DocumentCommitChange, Storage, SubmissionStatus,
    TaskAbortReason, TaskOptions, TaskOutcome, TaskOwnership, TaskRecord, TaskState, TaskStatus,
};
use pi_durable::Error;
use serde_json::{json, Value};

fn sqlite_path() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("session.sqlite");
    (directory, path)
}

/// Open the SQLite Harness without starting scheduling.
async fn open(path: &Path, setup: &Setup) -> (Harness, Conversation) {
    let storage: Arc<dyn Storage> = Arc::new(
        open_sqlite_storage(path, NodeSqliteStorageOptions::default())
            .await
            .expect("open sqlite"),
    );
    let settings = setup.settings.clone();
    let reports = setup.reports.clone();
    let mut options = HarnessOptions::new(setup.faux.clone(), setup.registry.clone());
    options.settings = Some(Arc::new(move || settings.lock().clone()));
    options.on_report = Some(Arc::new(move |error: &Error| {
        reports.lock().push(error.to_string())
    }));
    let harness = Harness::open(storage, options, ctx())
        .await
        .expect("open harness");
    let root = harness
        .root(
            Some(AgentChange {
                model: Change::Set(ModelRef::new("faux", "faux")),
                ..Default::default()
            }),
            ctx(),
        )
        .await
        .expect("root");
    (harness, root)
}

fn no_args() -> ExecuteToolOptions {
    ExecuteToolOptions::default()
}

fn text_item(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn with_text(text: &str) -> ToolExecutionResult {
    ToolExecutionResult {
        output: Some(vec![text_item(text)]),
        ..Default::default()
    }
}

fn is_terminal_aborted(task: &TaskRecord) -> bool {
    matches!(
        task.state,
        TaskState::Terminal {
            outcome: TaskOutcome::Aborted { .. }
        }
    )
}

fn reason_of(task: &TaskRecord) -> Option<String> {
    task.abort_reason.map(|reason| {
        serde_json::to_value(reason)
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned()
    })
}

async fn wait_done(harness: &Harness, id: pi_durable::ids::SubmissionId) {
    let settled = harness
        .submission(id, ctx())
        .await
        .unwrap()
        .expect("submission")
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
}

/// A task of kind `name` that works until it is signalled, aborting through `aborts`.
fn worker_task(
    name: &str,
    phases: Arc<Mutex<Vec<String>>>,
    aborts: Arc<Mutex<Vec<Option<String>>>>,
    started: Latch,
) -> Task {
    define_task(
        name,
        1,
        |_| Ok(json!({"phase": "work"})),
        move |task, runtime, context| {
            let (phases, aborts) = (phases.clone(), aborts.clone());
            async move {
                let reason = task.abort_reason.map(|reason| {
                    serde_json::to_value(reason)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_owned()
                });
                phases
                    .lock()
                    .push(format!("abort {}", reason.clone().unwrap_or_default()));
                aborts.lock().push(reason);
                runtime
                    .commit(
                        |_, _| async { Ok(Some(NextTaskState::aborted(None))) },
                        &context,
                    )
                    .await
            }
        },
    )
    .phase("work", {
        move |_task, runtime, _context| {
            let started = started.clone();
            async move {
                started.set();
                runtime.signal().wait().await;
                Err(Error::msg("aborted"))
            }
        }
    })
    .build()
}

/// Install `spawn` (creates `worker` below its own task and waits for it) and `batch` (calls `spawn` as a nested call).
fn add_spawn_and_batch(setup: &Setup, worker: &Task, spawned: Arc<Mutex<Option<TaskId>>>) {
    {
        let worker = worker.clone();
        add_tool(
            &setup.registry,
            tool("spawn", move |_, api, context| {
                let (worker, spawned) = (worker.clone(), spawned.clone());
                async move {
                    let id = api
                        .create_task(
                            &worker,
                            Value::Null,
                            TaskOptions::new(TaskOwnership::Task(api.task_id)),
                            &context,
                        )
                        .await?;
                    *spawned.lock() = Some(id);
                    api.runtime().wait_for_task(id, &context).await?;
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    add_tool(
        &setup.registry,
        tool("batch", |_, api, context| async move {
            api.execute_tool("spawn", jo(json!({})), &context, no_args())
                .await?;
            Ok(ToolExecutionResult::default())
        }),
    );
}

#[tokio::test]
async fn abandons_a_replay_unsafe_callers_unfinished_nested_calls_before_they_run_again() {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    let started_runs = Arc::new(AtomicUsize::new(0));
    let gated_runs = Arc::new(AtomicUsize::new(0));
    let running = Latch::new();
    let gated = Latch::new();
    // Replay-safe, so only the abandonment keeps it from rerunning.
    {
        let (started_runs, running) = (started_runs.clone(), running.clone());
        let mut started = tool("started", move |_, api, context| {
            let (started_runs, running) = (started_runs.clone(), running.clone());
            async move {
                started_runs.fetch_add(1, Ordering::SeqCst);
                out(&api, "partial\n");
                api.details(json!({"step": 1}), &context).await?;
                running.set();
                aborted(&context).await
            }
        });
        started.replay = Some(Replay::Safe);
        add_tool(&setup.registry, started);
    }
    {
        let gated_runs = gated_runs.clone();
        add_tool(
            &setup.registry,
            tool("gated", move |_, _, _| {
                let gated_runs = gated_runs.clone();
                async move {
                    gated_runs.fetch_add(1, Ordering::SeqCst);
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    // Holds `gated` in its `call` phase, before intent, until the Harness closes.
    {
        let gated = gated.clone();
        add_tool_hooks(
            &setup.registry,
            FnToolHooks::new().before(move |call, _, context| {
                let gated = gated.clone();
                async move {
                    if call.name != "gated" {
                        return Ok(None);
                    }
                    gated.set();
                    aborted(&context).await
                }
            }),
        );
    }
    add_tool(
        &setup.registry,
        tool("batch", |_, api, context| async move {
            let first = api.execute_tool("started", jo(json!({})), &context, no_args());
            let second = api.execute_tool("gated", jo(json!({})), &context, no_args());
            futures::try_join!(first, second)?;
            Ok(ToolExecutionResult::default())
        }),
    );
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open(&path, &setup).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    running.wait().await;
    gated.wait().await;
    harness.close(ctx()).await.unwrap();

    let (harness, root) = open(&path, &setup).await;
    let (stream, events) = collect_events(&root).await;
    harness.resume().unwrap();
    wait_done(&harness, id).await;
    harness.wait_for_idle(ctx()).await.unwrap();
    stream.stop().await;
    assert_eq!(
        (
            started_runs.load(Ordering::SeqCst),
            gated_runs.load(Ordering::SeqCst)
        ),
        (1, 0)
    );
    let nested = nested_tasks(&harness).await;
    assert_eq!(nested.len(), 2);
    for task in &nested {
        assert_eq!(task.abandon_on_restart, Some(true));
        assert!(task.abort_requested);
        assert_eq!(task.abort_reason, Some(TaskAbortReason::Restart));
        assert!(is_terminal_aborted(task), "{:?}", task.state);
    }
    let nested_result = |call_id: &str| -> NestedToolExecutionResult {
        serde_json::from_value(end_of(&events, call_id)["result"].clone()).expect("nested result")
    };
    let c1 = end_of(&events, "c1/1")["result"].clone();
    assert_eq!(codes(&nested_result("c1/1")), ["interrupted"]);
    assert_eq!(c1["isError"], true);
    assert_eq!(c1["details"], json!({"step": 1}));
    assert!(c1.get("structuredOutput").is_none(), "{c1}");
    assert_eq!(codes(&nested_result("c1/2")), ["abandoned"]);
    // The caller reports the interruption.
    let all = results(&all_entries(&root).await);
    assert_eq!(
        (all[0]["toolCallId"].as_str(), all[0]["isError"].as_bool()),
        (Some("c1"), Some(true))
    );
    assert_eq!(live(&harness, &root).await, LiveState::default());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn abandons_the_work_an_abandoned_nested_call_owns_which_never_runs_a_phase_again() {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    let phases: Arc<Mutex<Vec<String>>> = Arc::default();
    let aborts: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let started = Latch::new();
    // Phases log `work` through a wrapper: the shared `worker_task` logs only aborts.
    let worker = {
        let phases = phases.clone();
        let inner = worker_task(
            "test.worker",
            phases.clone(),
            aborts.clone(),
            started.clone(),
        );
        let work = inner.definition.phases["work"].clone();
        let abort = inner.definition.abort.clone();
        define_task(
            "test.worker",
            1,
            |_| Ok(json!({"phase": "work"})),
            move |task, runtime, context| abort(task, runtime, context),
        )
        .phase("work", move |task, runtime, context| {
            phases.lock().push("work".into());
            work(task, runtime, context)
        })
        .build()
    };
    install(
        &setup.registry,
        Extension::new("worker").with_task(worker.clone()),
    );
    let spawned: Arc<Mutex<Option<TaskId>>> = Arc::default();
    add_spawn_and_batch(&setup, &worker, spawned.clone());
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open(&path, &setup).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    started.wait().await;
    harness.close(ctx()).await.unwrap();

    let (harness, _root) = open(&path, &setup).await;
    harness.resume().unwrap();
    wait_done(&harness, id).await;
    harness.wait_for_idle(ctx()).await.unwrap();
    assert_eq!(
        phases
            .lock()
            .iter()
            .filter(|phase| phase.as_str() == "work")
            .count(),
        1
    );
    // The cascade passed the restart reason on.
    assert_eq!(*aborts.lock(), [Some("restart".to_owned())]);
    let worker_id = spawned.lock().unwrap();
    assert!(is_terminal_aborted(
        &harness.get_task(worker_id, ctx()).await.unwrap().unwrap()
    ));
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn keeps_an_abandoned_task_whose_definition_is_missing_waiting_until_it_is_installed_then_runs_its_abort(
) {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    let aborts: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let started = Latch::new();
    let worker = worker_task("test.late", Arc::default(), aborts.clone(), started.clone());
    install(
        &setup.registry,
        Extension::new("late").with_task(worker.clone()),
    );
    let spawned: Arc<Mutex<Option<TaskId>>> = Arc::default();
    add_spawn_and_batch(&setup, &worker, spawned.clone());
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open(&path, &setup).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    started.wait().await;
    harness.close(ctx()).await.unwrap();

    setup.registry.uninstall("late").unwrap();
    let (harness, _root) = open(&path, &setup).await;
    harness.resume().unwrap();
    let worker_id = spawned.lock().unwrap();
    wait_for(|| {
        let harness = harness.clone();
        async move {
            let inspected = harness.inspect(ctx()).await.unwrap();
            inspected
                .tasks
                .iter()
                .find(|task| task.record.id == worker_id)
                .is_some_and(|task| matches!(task.state, TaskInspectionState::Blocked { .. }))
        }
    })
    .await;
    assert_ne!(
        harness
            .get_task(worker_id, ctx())
            .await
            .unwrap()
            .unwrap()
            .state
            .status(),
        TaskStatus::Terminal
    );
    assert!(aborts.lock().is_empty());
    install(
        &setup.registry,
        Extension::new("late").with_task(worker.clone()),
    );
    wait_done(&harness, id).await;
    assert_eq!(*aborts.lock(), [Some("restart".to_owned())]);
    assert!(is_terminal_aborted(
        &harness.get_task(worker_id, ctx()).await.unwrap().unwrap()
    ));
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn orphans_an_abandoned_task_whose_definition_is_missing_once_an_abort_is_requested() {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    let started = Latch::new();
    let worker = worker_task("test.gone", Arc::default(), Arc::default(), started.clone());
    install(
        &setup.registry,
        Extension::new("gone").with_task(worker.clone()),
    );
    let spawned: Arc<Mutex<Option<TaskId>>> = Arc::default();
    add_spawn_and_batch(&setup, &worker, spawned.clone());
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open(&path, &setup).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    started.wait().await;
    harness.close(ctx()).await.unwrap();

    setup.registry.uninstall("gone").unwrap();
    let (harness, root) = open(&path, &setup).await;
    harness.resume().unwrap();
    let worker_id = spawned.lock().unwrap();
    wait_for(|| {
        let harness = harness.clone();
        async move {
            harness
                .get_task(worker_id, ctx())
                .await
                .unwrap()
                .is_some_and(|task| task.abort_reason == Some(TaskAbortReason::Restart))
        }
    })
    .await;
    root.abort(ctx(), Default::default()).await.unwrap();
    assert_eq!(
        harness
            .get_task(worker_id, ctx())
            .await
            .unwrap()
            .unwrap()
            .state,
        TaskState::Terminal {
            outcome: TaskOutcome::Orphaned {
                reason: "missing_task".into()
            }
        }
    );
    let settled = harness
        .submission(id, ctx())
        .await
        .unwrap()
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Unanswered);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn marks_nothing_when_the_reopened_harness_never_starts_scheduling() {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    let running = Latch::new();
    {
        let running = running.clone();
        add_tool(
            &setup.registry,
            tool("hang", move |_, _, context| {
                let running = running.clone();
                async move {
                    running.set();
                    aborted(&context).await
                }
            }),
        );
    }
    add_tool(
        &setup.registry,
        tool("batch", |_, api, context| async move {
            api.execute_tool("hang", jo(json!({})), &context, no_args())
                .await?;
            Ok(ToolExecutionResult::default())
        }),
    );
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open(&path, &setup).await;
    harness.resume().unwrap();
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    running.wait().await;
    harness.close(ctx()).await.unwrap();

    // An inspection-only open: no resume, no submission.
    let (harness, _root) = open(&path, &setup).await;
    assert_eq!(
        harness.inspect(ctx()).await.unwrap().scheduling,
        Scheduling::Paused
    );
    harness.close(ctx()).await.unwrap();

    let (harness, _root) = open(&path, &setup).await;
    let nested = nested_tasks(&harness).await;
    assert_eq!(nested[0].abandon_on_restart, Some(true));
    assert!(!nested[0].abort_requested);
    assert_eq!(nested[0].state.status(), TaskStatus::Pending);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn lets_a_replay_safe_callers_unfinished_nested_calls_recover_and_reattaches_to_them_by_key()
{
    let (_directory, path) = sqlite_path();
    let setup = setup();
    let safe_runs = Arc::new(AtomicUsize::new(0));
    let unsafe_runs = Arc::new(AtomicUsize::new(0));
    let caller_runs = Arc::new(AtomicUsize::new(0));
    let (running_safe, running_unsafe) = (Latch::new(), Latch::new());
    {
        let (safe_runs, running_safe) = (safe_runs.clone(), running_safe.clone());
        let mut safe = tool("safe", move |_, _, context| {
            let (safe_runs, running_safe) = (safe_runs.clone(), running_safe.clone());
            async move {
                let run = safe_runs.fetch_add(1, Ordering::SeqCst) + 1;
                if run == 1 {
                    running_safe.set();
                    return aborted(&context).await;
                }
                Ok(with_text(&format!("safe run {run}")))
            }
        });
        safe.replay = Some(Replay::Safe);
        add_tool(&setup.registry, safe);
    }
    {
        let (unsafe_runs, running_unsafe) = (unsafe_runs.clone(), running_unsafe.clone());
        add_tool(
            &setup.registry,
            tool("unsafe", move |_, _, context| {
                let (unsafe_runs, running_unsafe) = (unsafe_runs.clone(), running_unsafe.clone());
                async move {
                    unsafe_runs.fetch_add(1, Ordering::SeqCst);
                    running_unsafe.set();
                    aborted(&context).await
                }
            }),
        );
    }
    let nested_results: Arc<Mutex<Vec<NestedToolExecutionResult>>> = Arc::default();
    {
        let (caller_runs, nested_results) = (caller_runs.clone(), nested_results.clone());
        let mut batch = tool("batch", move |_, api, context| {
            let (caller_runs, nested_results) = (caller_runs.clone(), nested_results.clone());
            async move {
                caller_runs.fetch_add(1, Ordering::SeqCst);
                let (a, b) = futures::try_join!(
                    api.execute_tool("safe", jo(json!({})), &context, no_args()),
                    api.execute_tool("unsafe", jo(json!({})), &context, no_args()),
                )?;
                *nested_results.lock() = vec![a, b];
                Ok(ToolExecutionResult::default())
            }
        });
        batch.replay = Some(Replay::Safe);
        add_tool(&setup.registry, batch);
    }
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open(&path, &setup).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    running_safe.wait().await;
    running_unsafe.wait().await;
    harness.close(ctx()).await.unwrap();

    let (harness, _root) = open(&path, &setup).await;
    harness.resume().unwrap();
    wait_done(&harness, id).await;
    assert_eq!(
        (
            safe_runs.load(Ordering::SeqCst),
            unsafe_runs.load(Ordering::SeqCst),
            caller_runs.load(Ordering::SeqCst)
        ),
        (2, 1, 2)
    );
    // Default keys follow call order, so the rerun found both calls.
    let nested = nested_tasks(&harness).await;
    assert_eq!(nested.len(), 2);
    for task in &nested {
        assert_eq!(task.abandon_on_restart, None);
        assert_eq!(task.abort_reason, None);
    }
    let found = nested_results.lock().clone();
    assert_eq!(ntext(&found[0]), "safe run 2");
    assert_eq!(codes(&found[1]), ["interrupted"]);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn clears_the_slots_of_nested_calls_an_earlier_attempt_finished_when_the_rerun_makes_none() {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    let finished = Latch::new();
    let attempts = Arc::new(AtomicUsize::new(0));
    add_tool(
        &setup.registry,
        tool("quick", |_, _, _| async { Ok(with_text("ok")) }),
    );
    {
        let (finished, attempts) = (finished.clone(), attempts.clone());
        let mut caller = tool("caller", move |_, api, context| {
            let (finished, attempts) = (finished.clone(), attempts.clone());
            async move {
                let attempt = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                if attempt == 1 {
                    api.execute_tool("quick", jo(json!({})), &context, no_args())
                        .await?;
                    finished.set();
                    return aborted(&context).await;
                }
                Ok(with_text("done"))
            }
        });
        caller.replay = Some(Replay::Safe);
        add_tool(&setup.registry, caller);
    }
    setup.faux.respond([call("caller", "c1"), done()]);
    let (harness, root) = open(&path, &setup).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    finished.wait().await;
    // The finished nested call's slot is still listed, below its running caller.
    assert_eq!(
        live(&harness, &root)
            .await
            .nested_tools
            .map(|slots| slots.len()),
        Some(1)
    );
    harness.close(ctx()).await.unwrap();

    let (harness, _root) = open(&path, &setup).await;
    let slots_after_caller: Arc<Mutex<Option<usize>>> = Arc::default();
    let _unsubscribe = {
        let slots_after_caller = slots_after_caller.clone();
        harness
            .session()
            .subscribe_commits(move |publication, _| {
                for change in &publication.changes {
                    let CommitChange::Task(task) = change else {
                        continue;
                    };
                    if task.kind != "pi.tool"
                        || task.input["kind"] != "model"
                        || !matches!(task.state, TaskState::Terminal { .. })
                    {
                        continue;
                    }
                    let live = publication.changes.iter().find_map(|each| match each {
                        CommitChange::Document(DocumentCommitChange::Document {
                            record,
                            value,
                            ..
                        }) if record.kind == "pi.live" => Some(value.clone()),
                        _ => None,
                    });
                    let count = live
                        .flatten()
                        .and_then(|value| {
                            value
                                .get("nestedTools")
                                .and_then(Value::as_array)
                                .map(|slots| slots.len())
                        })
                        .unwrap_or(0);
                    *slots_after_caller.lock() = Some(count);
                }
            })
            .unwrap()
    };
    harness.resume().unwrap();
    wait_done(&harness, id).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    // The caller's terminal commit removed the slot, though the rerun made no nested call.
    assert_eq!(*slots_after_caller.lock(), Some(0));
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn aborts_a_nested_call_an_earlier_attempt_of_a_replay_safe_caller_left_running_and_the_rerun_never_made_again(
) {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    let running = Latch::new();
    let attempts = Arc::new(AtomicUsize::new(0));
    {
        let running = running.clone();
        let mut slow = tool("slow", move |_, _, context| {
            let running = running.clone();
            async move {
                running.set();
                aborted(&context).await
            }
        });
        slow.replay = Some(Replay::Safe);
        add_tool(&setup.registry, slow);
    }
    {
        let attempts = attempts.clone();
        let mut caller = tool("caller", move |_, api, context| {
            let attempts = attempts.clone();
            async move {
                let attempt = attempts.fetch_add(1, Ordering::SeqCst) + 1;
                // Only the first attempt calls `slow`; the rerun after the restart returns at once.
                if attempt == 1 {
                    let options = ExecuteToolOptions {
                        key: Some("slow".into()),
                        progress: None,
                    };
                    api.execute_tool("slow", jo(json!({})), &context, options)
                        .await?;
                }
                Ok(with_text("done"))
            }
        });
        caller.replay = Some(Replay::Safe);
        add_tool(&setup.registry, caller);
    }
    setup.faux.respond([call("caller", "c1"), done()]);
    let (harness, root) = open(&path, &setup).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    running.wait().await;
    harness.close(ctx()).await.unwrap();

    let (harness, _root) = open(&path, &setup).await;
    harness.resume().unwrap();
    wait_done(&harness, id).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    // The rerun's settlement found the leftover call among the tasks it owns and aborted it.
    let nested = nested_tasks(&harness).await;
    assert!(is_terminal_aborted(&nested[0]), "{:?}", nested[0].state);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reattaches_a_replay_safe_caller_by_default_and_explicit_keys_and_rejects_a_rerun_that_calls_differently(
) {
    for order in ["same", "swapped"] {
        let (_directory, path) = sqlite_path();
        let setup = setup();
        let runs: Arc<Mutex<Vec<String>>> = Arc::default();
        {
            let runs = runs.clone();
            add_tool(
                &setup.registry,
                tool("echo", move |args, _, _| {
                    let runs = runs.clone();
                    async move {
                        let text = args
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        runs.lock().push(text.clone());
                        Ok(with_text(&format!("echo {text}")))
                    }
                }),
            );
        }
        let blocked = Latch::new();
        let caller_runs = Arc::new(AtomicUsize::new(0));
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        {
            let (blocked, caller_runs, seen) = (blocked.clone(), caller_runs.clone(), seen.clone());
            let mut batch = tool("batch", move |_, api, context| {
                let (blocked, caller_runs, seen) =
                    (blocked.clone(), caller_runs.clone(), seen.clone());
                async move {
                    let run = caller_runs.fetch_add(1, Ordering::SeqCst) + 1;
                    let first = if run == 2 && order == "swapped" {
                        "b"
                    } else {
                        "a"
                    };
                    let one = api
                        .execute_tool("echo", jo(json!({"text": first})), &context, no_args())
                        .await?;
                    let options = ExecuteToolOptions {
                        key: Some("named".into()),
                        progress: None,
                    };
                    let named = api
                        .execute_tool("echo", jo(json!({"text": "named"})), &context, options)
                        .await?;
                    if run == 1 {
                        blocked.set();
                        return aborted(&context).await;
                    }
                    *seen.lock() = vec![ntext(&one), ntext(&named)];
                    Ok(ToolExecutionResult::default())
                }
            });
            batch.replay = Some(Replay::Safe);
            add_tool(&setup.registry, batch);
        }
        setup.faux.respond([call("batch", "c1"), done()]);
        let (harness, root) = open(&path, &setup).await;
        harness.resume().unwrap();
        let id = root
            .submit(SubmissionDraft::input("go"), ctx())
            .await
            .unwrap()
            .id;
        blocked.wait().await;
        harness.close(ctx()).await.unwrap();

        let (harness, root) = open(&path, &setup).await;
        harness.resume().unwrap();
        wait_done(&harness, id).await;
        let all = results(&all_entries(&root).await);
        if order == "same" {
            assert_eq!(*runs.lock(), ["a", "named"]);
            assert_eq!(*seen.lock(), ["echo a", "echo named"]);
            assert_eq!(all[0]["isError"], false);
        } else {
            // Key 1 was made with other arguments: the rerun throws instead of reusing a different call's result.
            assert_eq!(*runs.lock(), ["a", "named"]);
            assert_eq!(all[0]["isError"], true);
            assert!(
                result_text(&all[0])
                    .contains("Nested call c1/1 was already made with another tool"),
                "{}",
                result_text(&all[0])
            );
        }
        harness.close(ctx()).await.unwrap();
    }
}

#[tokio::test]
async fn abandons_the_child_tasks_a_replay_unsafe_tool_created_and_awaited_in_memory() {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    let phases: Arc<Mutex<Vec<String>>> = Arc::default();
    let started = Latch::new();
    let worker = {
        let phases = phases.clone();
        let inner = worker_task(
            "test.direct-worker",
            phases.clone(),
            Arc::default(),
            started.clone(),
        );
        let work = inner.definition.phases["work"].clone();
        let abort = inner.definition.abort.clone();
        define_task(
            "test.direct-worker",
            1,
            |_| Ok(json!({"phase": "work"})),
            move |task, runtime, context| abort(task, runtime, context),
        )
        .phase("work", move |task, runtime, context| {
            phases.lock().push("work".into());
            work(task, runtime, context)
        })
        .build()
    };
    install(
        &setup.registry,
        Extension::new("direct-worker").with_task(worker.clone()),
    );
    {
        let worker = worker.clone();
        add_tool(
            &setup.registry,
            tool("work", move |_, api, context| {
                let worker = worker.clone();
                async move {
                    let id = api
                        .create_task(
                            &worker,
                            Value::Null,
                            TaskOptions::new(TaskOwnership::Task(api.task_id)),
                            &context,
                        )
                        .await?;
                    api.runtime().wait_for_task(id, &context).await?;
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    setup.faux.respond([call("work", "c1"), done()]);
    let (harness, root) = open(&path, &setup).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    started.wait().await;
    harness.close(ctx()).await.unwrap();

    let (harness, _root) = open(&path, &setup).await;
    harness.resume().unwrap();
    wait_done(&harness, id).await;
    assert_eq!(*phases.lock(), ["work", "abort restart"]);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn leaves_background_work_under_an_abandoned_nested_call_running_and_settles_without_it() {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    let started = Latch::new();
    let background = {
        let started = started.clone();
        define_task(
            "test.background",
            1,
            |_| Ok(json!({"phase": "work"})),
            |_task, runtime, context| async move {
                runtime
                    .commit(
                        |_, _| async { Ok(Some(NextTaskState::aborted(None))) },
                        &context,
                    )
                    .await
            },
        )
        .phase("work", move |_task, runtime, _context| {
            let started = started.clone();
            async move {
                started.set();
                runtime.signal().wait().await;
                Err(Error::msg("aborted"))
            }
        })
        .build()
    };
    install(
        &setup.registry,
        Extension::new("background").with_task(background.clone()),
    );
    let spawned: Arc<Mutex<Option<TaskId>>> = Arc::default();
    {
        let (background, spawned) = (background.clone(), spawned.clone());
        add_tool(
            &setup.registry,
            tool("spawn", move |_, api, context| {
                let (background, spawned) = (background.clone(), spawned.clone());
                async move {
                    // A conversation the call owns, with background work in it, as a persistent subagent has.
                    let task_id = api.task_id;
                    let id = api
                        .commit(
                            move |tx: Tx| async move {
                                let child = tx
                                    .create_conversation(ConversationOwnership::Task(task_id))
                                    .await?;
                                let options = TaskOptions {
                                    conversation_id: Some(child.id),
                                    background: Some(true),
                                    ..TaskOptions::new(TaskOwnership::Conversation)
                                };
                                tx.create_task(&background, Value::Null, options).await
                            },
                            &context,
                        )
                        .await?;
                    *spawned.lock() = Some(id);
                    aborted(&context).await
                }
            }),
        );
    }
    add_tool(
        &setup.registry,
        tool("batch", |_, api, context| async move {
            api.execute_tool("spawn", jo(json!({})), &context, no_args())
                .await?;
            Ok(ToolExecutionResult::default())
        }),
    );
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open(&path, &setup).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    started.wait().await;
    harness.close(ctx()).await.unwrap();

    let (harness, _root) = open(&path, &setup).await;
    harness.resume().unwrap();
    wait_done(&harness, id).await;
    let nested = nested_tasks(&harness).await;
    assert_eq!(reason_of(&nested[0]).as_deref(), Some("restart"));
    assert!(matches!(nested[0].state, TaskState::Terminal { .. }));
    let background_id = spawned.lock().unwrap();
    wait_for(|| {
        let harness = harness.clone();
        async move {
            let record = harness
                .get_task(background_id, ctx())
                .await
                .unwrap()
                .unwrap();
            !record.abort_requested && record.state.status() == TaskStatus::Running
        }
    })
    .await;
    harness.abort_task(background_id, ctx()).await.unwrap();
    harness.close(ctx()).await.unwrap();
}
