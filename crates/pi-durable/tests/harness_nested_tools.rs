//! Port of `test/harness-nested-tools.test.ts`.
//!
//! Differences from the TS file:
//! - Reopen cases run over `SqliteStorage` on a temporary file, as the TS file does.
//! - A nested call the caller does not await (a JS promise that starts at once) is `detach()` from
//!   `harness_nested_support`: its first poll registers the admission, the rest runs on a spawned task.
//! - "gives callers a result with its task ID and only diagnostics for a nested call the scheduler faulted": the TS
//!   case faults the task with a `bigint` in `details`, which `serde_json::Value` cannot hold. The Rust case faults the
//!   task with an `after_tool` hook that throws for the nested call, which takes the same scheduler path.
//! - "stores one document per nested call": the `Storage.commit` wrapper is `ControlledStorage::commits`.
//!
//! Dropped cases:
//! - "runs a nested call whose repaired arguments set an optional property to undefined": `undefined` property values
//!   exist only in JS (`serde_json::Value` has no such value).

mod harness_more_support;
mod harness_nested_support;
mod harness_support;
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use harness_more_support::*;
use harness_nested_support::*;
use harness_support::*;
use parking_lot::Mutex;
use pi_chord::context::{with_abort_signal, AbortController};
use pi_durable::harness::live::{live_doc, LiveState};
use pi_durable::harness::tool::{nested_call_doc, tool_task, ExecuteToolOptions};
use pi_durable::harness::types::NestedToolExecutionResult;
use pi_durable::harness::usage::usage_doc;
use pi_durable::harness::{
    BeforeToolDecision, Replay, SubmissionDraft, ToolDiagnostic, ToolExecutionResult,
};
use pi_durable::session::Tx;
use pi_durable::storage::sqlite::{open_sqlite_storage, NodeSqliteStorageOptions};
use pi_durable::types::{
    EntryDraft, Storage, StorageWrite, SubmissionStatus, TaskOptions, TaskOutcome, TaskOwnership,
    TaskRecord, TaskState,
};
use serde_json::{json, Value};
use support::ControlledStorage;

fn kind_of(task: &TaskRecord) -> String {
    task.input["kind"].as_str().unwrap_or("").to_owned()
}

fn outcome(task: &TaskRecord) -> TaskOutcome {
    match &task.state {
        TaskState::Terminal { outcome } => outcome.clone(),
        other => panic!("task {} is not terminal: {other:?}", task.id),
    }
}

/// The `kind` of the result a tool task stored (`nested` or `model`), and the outcome's status.
fn status_and_kind(task: &TaskRecord) -> (&'static str, Option<String>) {
    match outcome(task) {
        TaskOutcome::Completed { result } => {
            ("completed", result["kind"].as_str().map(str::to_owned))
        }
        TaskOutcome::Aborted { result, .. } => (
            "aborted",
            result.and_then(|r| r["kind"].as_str().map(str::to_owned)),
        ),
        TaskOutcome::Failed { result, .. } => (
            "failed",
            result.and_then(|r| r["kind"].as_str().map(str::to_owned)),
        ),
        TaskOutcome::Faulted { .. } => ("faulted", None),
        TaskOutcome::Orphaned { .. } => ("orphaned", None),
    }
}

async fn nested_only(harness: &pi_durable::harness::Harness) -> Vec<TaskRecord> {
    nested_tasks(harness).await
}

fn sqlite_path() -> (tempfile::TempDir, std::path::PathBuf) {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("session.sqlite");
    (directory, path)
}

async fn sqlite(path: &std::path::Path) -> Arc<dyn Storage> {
    Arc::new(
        open_sqlite_storage(path, NodeSqliteStorageOptions::default())
            .await
            .expect("open sqlite"),
    )
}

fn text_item(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn result_with_text(text: &str) -> ToolExecutionResult {
    ToolExecutionResult {
        output: Some(vec![text_item(text)]),
        ..Default::default()
    }
}

fn no_args() -> ExecuteToolOptions {
    ExecuteToolOptions::default()
}

fn keyed(key: &str) -> ExecuteToolOptions {
    ExecuteToolOptions {
        key: Some(key.into()),
        progress: None,
    }
}

fn slot_view(slots: &[pi_durable::harness::live::ToolSlot]) -> Vec<(String, String)> {
    slots
        .iter()
        .map(|slot| (slot.call_id.clone(), slot.status.clone()))
        .collect()
}

#[tokio::test]
async fn stores_one_document_per_nested_call_keyed_by_its_key_written_only_by_that_call() {
    let setup = setup();
    add_tool(&setup.registry, echo_tool().0);
    add_tool(
        &setup.registry,
        tool("batch", |_, api, context| async move {
            let (a, b) = tokio::join!(
                api.execute_tool("echo", jo(json!({"text": "a"})), &context, no_args()),
                api.execute_tool("echo", jo(json!({"text": "b"})), &context, keyed("named")),
            );
            a?;
            b?;
            Ok(ToolExecutionResult::default())
        }),
    );
    setup.faux.respond([call("batch", "c1"), done()]);
    let storage = ControlledStorage::new();
    let dyn_storage: Arc<dyn Storage> = storage.clone();
    let (harness, root) = open_chat(dyn_storage, &setup).await;
    harness.resume().unwrap();
    go(&root).await;
    // Per document created, the key of the nested call it holds.
    let nested: Vec<(String, Option<String>)> = storage
        .commits
        .lock()
        .iter()
        .flatten()
        .filter_map(|write| match write {
            StorageWrite::DocumentCreate { record, .. } if record.kind.starts_with("pi.tool.") => {
                Some((record.kind.clone(), record.key.clone()))
            }
            _ => None,
        })
        .collect();
    let kind = nested_call_doc().definition.kind.clone();
    assert_eq!(
        nested,
        [
            (kind.clone(), Some("1".to_owned())),
            (kind, Some("named".to_owned()))
        ]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn rejects_a_nested_call_of_an_aborted_caller_and_leaves_no_document_for_it() {
    let setup = setup();
    add_tool(&setup.registry, echo_tool().0);
    let started = Latch::new();
    let marked = Latch::new();
    let rejected: Arc<Mutex<Option<String>>> = Arc::default();
    let caller: Arc<Mutex<Option<pi_durable::ids::TaskId>>> = Arc::default();
    {
        let (started, marked, rejected, caller) = (
            started.clone(),
            marked.clone(),
            rejected.clone(),
            caller.clone(),
        );
        add_tool(
            &setup.registry,
            tool("late", move |_, api, _| {
                let (started, marked, rejected, caller) = (
                    started.clone(),
                    marked.clone(),
                    rejected.clone(),
                    caller.clone(),
                );
                async move {
                    *caller.lock() = Some(api.task_id);
                    started.set();
                    marked.wait().await;
                    // Its context is aborted too, so pass one that is not: the admission itself must refuse.
                    if let Err(error) = api
                        .execute_tool("echo", jo(json!({"text": "a"})), ctx(), no_args())
                        .await
                    {
                        *rejected.lock() = Some(error.to_string());
                    }
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    setup.faux.respond([call("late", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    started.wait().await;
    let caller_id = caller.lock().unwrap();
    harness
        .commit(
            move |tx: Tx| async move {
                let record = tx.task(caller_id).await?.expect("caller task");
                tx.set_task(TaskRecord {
                    abort_requested: true,
                    ..record
                })
            },
            ctx(),
        )
        .await
        .unwrap();
    marked.set();
    submission.wait(ctx()).await.unwrap();
    let message = rejected
        .lock()
        .clone()
        .expect("the nested call was rejected");
    assert!(
        message.contains("abort mark")
            || message.contains("aborted")
            || message.contains("has settled"),
        "{message}"
    );
    let document = harness
        .session()
        .snapshot_family(nested_call_doc(), caller_id, "1", ctx())
        .await
        .unwrap();
    assert!(document.is_none());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn runs_a_nested_call_as_its_own_tool_task_and_returns_its_result_to_the_caller_not_the_transcript(
) {
    let setup = setup();
    add_tool(&setup.registry, echo_tool().0);
    let nested: Arc<Mutex<Option<NestedToolExecutionResult>>> = Arc::default();
    {
        let nested = nested.clone();
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let nested = nested.clone();
                async move {
                    let result = api
                        .execute_tool("echo", jo(json!({"text": "a"})), &context, no_args())
                        .await?;
                    let text = format!("got {}", ntext(&result));
                    *nested.lock() = Some(result);
                    Ok(result_with_text(&text))
                }
            }),
        );
    }
    let run = run(&setup, [call("batch", "c1"), done()]).await;
    assert_eq!(run.status, SubmissionStatus::Done);
    let tasks = tool_tasks(&run.harness).await;
    let (parent, child) = (&tasks[0], &tasks[1]);
    let nested = nested.lock().clone().unwrap();
    assert_eq!(nested.task_id, child.id);
    assert_eq!(nested.structured_output, Some(json!("echo a")));
    assert!(!nested.is_error);
    assert!(nested.diagnostics.is_empty());
    assert!(nested.duration_ms.is_some());
    // One result entry: the model-issued call's, which records nothing of its nested calls.
    let all = results(&run.entries);
    assert_eq!(
        all.iter()
            .map(|r| (r["toolCallId"].as_str().unwrap().to_owned(), result_text(r)))
            .collect::<Vec<_>>(),
        [("c1".to_owned(), "got echo a".to_owned())]
    );
    assert!(all[0].get("nestedCalls").is_none());
    assert_eq!(parent.input["kind"], "model");
    assert_eq!(parent.input["callId"], "c1");
    assert_eq!(child.owner, Some(parent.id));
    assert_eq!(
        child.input,
        json!({
            "kind": "nested",
            "parent": parent.id,
            "parentCallId": "c1",
            "key": "1",
            "call": {"type": "toolCall", "id": "c1/1", "name": "echo", "arguments": {"text": "a"}}
        })
    );
    // The receipt stays small: the result lived in the caller's documents, which retired with it.
    assert_eq!(
        child.state,
        TaskState::Terminal {
            outcome: TaskOutcome::Completed {
                result: json!({"kind": "nested"})
            }
        }
    );
    assert!(run
        .harness
        .session()
        .snapshot_family(nested_call_doc(), parent.id, "1", ctx())
        .await
        .unwrap()
        .is_none());
    assert_eq!(live(&run.harness, &run.root).await, LiveState::default());
    run.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn gives_each_nested_call_its_own_task_and_call_id() {
    let setup = setup();
    let seen: Arc<Mutex<Vec<(pi_durable::ids::TaskId, String)>>> = Arc::default();
    {
        let seen = seen.clone();
        add_tool(
            &setup.registry,
            tool("who", move |_, api, _| {
                let seen = seen.clone();
                async move {
                    seen.lock().push((api.task_id, api.call_id.clone()));
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    add_tool(
        &setup.registry,
        tool("batch", |_, api, context| async move {
            let (a, b) = tokio::join!(
                api.execute_tool("who", jo(json!({})), &context, keyed("a")),
                api.execute_tool("who", jo(json!({})), &context, keyed("b")),
            );
            a?;
            b?;
            Ok(ToolExecutionResult::default())
        }),
    );
    let run = run(&setup, [call("batch", "c1"), done()]).await;
    let seen = seen.lock().clone();
    let mut call_ids: Vec<String> = seen.iter().map(|each| each.1.clone()).collect();
    call_ids.sort();
    assert_eq!(call_ids, ["c1/a", "c1/b"]);
    assert_eq!(
        seen.iter()
            .map(|each| each.0)
            .collect::<std::collections::HashSet<_>>()
            .len(),
        2
    );
    run.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn runs_the_tool_hooks_on_nested_calls_which_see_their_parent() {
    let setup = setup();
    let (echo, echo_runs) = echo_tool();
    add_tool(&setup.registry, echo);
    let parents: Arc<Mutex<Vec<Option<(pi_durable::ids::TaskId, String)>>>> = Arc::default();
    {
        let parents = parents.clone();
        add_tool_hooks(
            &setup.registry,
            FnToolHooks::new()
                .before(move |call, _, _| {
                    let parents = parents.clone();
                    async move {
                        parents.lock().push(call.parent.clone());
                        if call.parent.is_some() && call.arguments["text"] == "secret" {
                            return Ok(Some(BeforeToolDecision {
                                block: Some("no secrets".into()),
                                ..Default::default()
                            }));
                        }
                        Ok(None)
                    }
                })
                .after(|call, result, _, _| async move {
                    Ok(call.parent.map(|_| ToolExecutionResult {
                        output: Some(vec![text_item("rewritten")]),
                        ..result
                    }))
                }),
        );
    }
    let nested: Arc<Mutex<Vec<NestedToolExecutionResult>>> = Arc::default();
    {
        let nested = nested.clone();
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let nested = nested.clone();
                async move {
                    let first = api
                        .execute_tool("echo", jo(json!({"text": "secret"})), &context, no_args())
                        .await?;
                    let second = api
                        .execute_tool("echo", jo(json!({"text": "public"})), &context, no_args())
                        .await?;
                    nested.lock().extend([first, second]);
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    let run = run(&setup, [call("batch", "c1"), done()]).await;
    let parent = tool_tasks(&run.harness).await.remove(0);
    let expected = Some((parent.id, "c1".to_owned()));
    assert_eq!(*parents.lock(), [None, expected.clone(), expected]);
    let nested = nested.lock().clone();
    assert!(nested[0].is_error);
    assert_eq!(
        nested[0].diagnostics,
        [ToolDiagnostic {
            severity: "error".into(),
            message: "Tool call blocked: no secrets".into(),
            code: Some("blocked".into())
        }]
    );
    assert_eq!(ntext(&nested[1]), "rewritten");
    assert_eq!(echo_runs.load(Ordering::SeqCst), 1);
    run.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn returns_an_error_result_for_an_unavailable_tool_and_invalid_arguments() {
    let setup = setup();
    add_tool(&setup.registry, echo_tool().0);
    let nested: Arc<Mutex<Vec<NestedToolExecutionResult>>> = Arc::default();
    {
        let nested = nested.clone();
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let nested = nested.clone();
                async move {
                    let first = api
                        .execute_tool("missing", jo(json!({})), &context, no_args())
                        .await?;
                    let second = api
                        .execute_tool(
                            "echo",
                            jo(json!({"text": {"not": "a string"}})),
                            &context,
                            no_args(),
                        )
                        .await?;
                    nested.lock().extend([first, second]);
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    let run = run(&setup, [call("batch", "c1"), done()]).await;
    let seen: Vec<(bool, Option<String>)> = nested
        .lock()
        .iter()
        .map(|result| {
            (
                result.is_error,
                result.diagnostics.first().and_then(|d| d.code.clone()),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (true, Some("tool_unavailable".to_owned())),
            (true, Some("invalid_arguments".to_owned()))
        ]
    );
    run.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn returns_the_call_a_key_already_names_and_rejects_reusing_the_key_for_another_call() {
    let setup = setup();
    let (echo, echo_runs) = echo_tool();
    add_tool(&setup.registry, echo);
    let reused: Arc<Mutex<Option<NestedToolExecutionResult>>> = Arc::default();
    {
        let reused = reused.clone();
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let reused = reused.clone();
                async move {
                    api.execute_tool("echo", jo(json!({"text": "a"})), &context, keyed("k"))
                        .await?;
                    *reused.lock() = Some(
                        api.execute_tool("echo", jo(json!({"text": "a"})), &context, keyed("k"))
                            .await?,
                    );
                    api.execute_tool("echo", jo(json!({"text": "b"})), &context, keyed("k"))
                        .await?;
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    let run = run(&setup, [call("batch", "c1"), done()]).await;
    assert_eq!(echo_runs.load(Ordering::SeqCst), 1);
    assert_eq!(ntext(reused.lock().as_ref().unwrap()), "echo a");
    assert!(
        result_text(&results(&run.entries)[0])
            .contains("Nested call c1/k was already made with another tool or other arguments"),
        "{}",
        result_text(&results(&run.entries)[0])
    );
    run.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn matches_a_reused_keys_arguments_regardless_of_key_order() {
    let setup = setup();
    let runs = Arc::new(AtomicUsize::new(0));
    {
        let runs = runs.clone();
        let mut pair = tool("pair", move |args, _, _| {
            let runs = runs.clone();
            async move {
                runs.fetch_add(1, Ordering::SeqCst);
                Ok(result_with_text(&format!(
                    "{}{}",
                    args["a"].as_str().unwrap(),
                    args["b"].as_str().unwrap()
                )))
            }
        });
        pair.parameters = json!({
            "type": "object",
            "properties": {"a": {"type": "string"}, "b": {"type": "string"}},
            "required": ["a", "b"]
        });
        add_tool(&setup.registry, pair);
    }
    let nested: Arc<Mutex<Vec<NestedToolExecutionResult>>> = Arc::default();
    {
        let nested = nested.clone();
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let nested = nested.clone();
                async move {
                    let first = api
                        .execute_tool(
                            "pair",
                            jo(json!({"a": "x", "b": "y"})),
                            &context,
                            keyed("k"),
                        )
                        .await?;
                    let second = api
                        .execute_tool(
                            "pair",
                            jo(json!({"b": "y", "a": "x"})),
                            &context,
                            keyed("k"),
                        )
                        .await?;
                    nested.lock().extend([first, second]);
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    let run = run(&setup, [call("batch", "c1"), done()]).await;
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(
        nested.lock().iter().map(ntext).collect::<Vec<_>>(),
        ["xy", "xy"]
    );
    run.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn aborts_the_nested_calls_a_caller_left_running_when_it_returns_keeping_their_details() {
    let setup = setup();
    let running = Latch::new();
    {
        let running = running.clone();
        add_tool(
            &setup.registry,
            tool("hang", move |_, api, context| {
                let running = running.clone();
                async move {
                    out(&api, "partial\n");
                    api.details(json!({"step": 1}), &context).await?;
                    running.set();
                    aborted(&context).await
                }
            }),
        );
    }
    {
        let running = running.clone();
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let running = running.clone();
                async move {
                    detach(&api, &context, "hang", json!({}), no_args());
                    running.wait().await;
                    Ok(result_with_text("returned early"))
                }
            }),
        );
    }
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let (stream, events) = collect_events(&root).await;
    let settled = go(&root).await;
    assert_eq!(settled.status, SubmissionStatus::Done);
    harness.wait_for_idle(ctx()).await.unwrap();
    stream.stop().await;
    let all = results(&all_entries(&root).await);
    assert_eq!(result_text(&all[0]), "returned early");
    let tasks = tool_tasks(&harness).await;
    assert_eq!(
        status_and_kind(&tasks[1]),
        ("aborted", Some("nested".to_owned()))
    );
    // The aborted call's result keeps its details; programs get no partial output, which only the model read.
    let child_end = end_of(&events, "c1/1");
    assert_eq!(child_end["result"]["isError"], true);
    assert_eq!(child_end["result"]["details"], json!({"step": 1}));
    assert!(
        child_end["result"].get("structuredOutput").is_none(),
        "{child_end}"
    );
    // The nested call ends, with its result, before its caller.
    let order: Vec<(String, bool)> = ends(&events)
        .iter()
        .map(|event| {
            (
                event["toolCallId"].as_str().unwrap().to_owned(),
                event.get("result").is_some(),
            )
        })
        .collect();
    assert_eq!(order, [("c1/1".to_owned(), true), ("c1".to_owned(), false)]);
    assert_eq!(live(&harness, &root).await, LiveState::default());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn records_a_nested_calls_usage_under_its_tool() {
    let setup = setup();
    let usage = json!({
        "input": 1, "output": 2, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 3,
        "cost": {"input": 0.1, "output": 0.2, "cacheRead": 0, "cacheWrite": 0, "total": 0.3}
    });
    {
        let usage = usage.clone();
        add_tool(
            &setup.registry,
            tool("paid", move |_, _, _| {
                let usage = usage.clone();
                async move {
                    Ok(ToolExecutionResult {
                        usage: Some(usage),
                        ..Default::default()
                    })
                }
            }),
        );
    }
    add_tool(
        &setup.registry,
        tool("batch", |_, api, context| async move {
            api.execute_tool("paid", jo(json!({})), &context, no_args())
                .await?;
            Ok(ToolExecutionResult::default())
        }),
    );
    let run = run(&setup, [call("batch", "c1"), done()]).await;
    let state = run
        .harness
        .session()
        .snapshot(usage_doc(), run.root.id, ctx())
        .await
        .unwrap()
        .expect("usage");
    assert_eq!(state["tools"], json!({"paid": usage}));
    run.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reports_nested_calls_in_pi_live_nested_tools_and_as_tool_events_with_their_parent() {
    let setup = setup();
    let release = Latch::new();
    let running = Latch::new();
    {
        let (release, running) = (release.clone(), running.clone());
        add_tool(
            &setup.registry,
            tool("slow", move |_, api, context| {
                let (release, running) = (release.clone(), running.clone());
                async move {
                    out(&api, "working\n");
                    api.details(json!({"step": 1}), &context).await?;
                    running.set();
                    release.wait().await;
                    Ok(result_with_text("slow done"))
                }
            }),
        );
    }
    add_tool(
        &setup.registry,
        tool("batch", |_, api, context| async move {
            let result = api
                .execute_tool("slow", jo(json!({})), &context, no_args())
                .await?;
            Ok(result_with_text(&ntext(&result)))
        }),
    );
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let (stream, events) = collect_events(&root).await;
    assert_eq!(stream.snapshot["nestedTools"], json!([]));
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    running.wait().await;
    let state = live(&harness, &root).await;
    let slots = state.nested_tools.expect("nested tools");
    assert_eq!(slots.len(), 1);
    let slot = &slots[0];
    assert_eq!(
        (
            slot.call_id.as_str(),
            slot.parent_call_id.as_deref(),
            slot.name.as_str(),
            slot.status.as_str()
        ),
        ("c1/1", Some("c1"), "slow", "running")
    );
    assert!(slot.parent_task_id.is_some() && slot.task_id.is_some());
    assert_eq!(slot.arguments, Some(jo(json!({}))));
    assert_eq!(slot.output.as_deref(), Some("working\n"));
    assert_eq!(slot.details, Some(json!({"step": 1})));
    release.set();
    submission.wait(ctx()).await.unwrap();
    harness.wait_for_idle(ctx()).await.unwrap();
    stream.stop().await;
    let snapshot = events.lock().clone();
    let tools: Vec<(String, String, Option<String>)> = snapshot
        .iter()
        .filter(|event| {
            event["type"] == "tool_execution_start" || event["type"] == "tool_execution_end"
        })
        .map(|event| {
            (
                event["type"].as_str().unwrap().to_owned(),
                event["toolCallId"].as_str().unwrap().to_owned(),
                event["parentToolCallId"].as_str().map(str::to_owned),
            )
        })
        .collect();
    assert_eq!(
        tools,
        [
            ("tool_execution_start".to_owned(), "c1".to_owned(), None),
            (
                "tool_execution_start".to_owned(),
                "c1/1".to_owned(),
                Some("c1".to_owned())
            ),
            (
                "tool_execution_end".to_owned(),
                "c1/1".to_owned(),
                Some("c1".to_owned())
            ),
            ("tool_execution_end".to_owned(), "c1".to_owned(), None),
        ]
    );
    let nested_end = end_of(&events, "c1/1");
    assert_eq!(nested_end["result"]["structuredOutput"], "slow done");
    assert_eq!(nested_end["result"]["isError"], false);
    // Events name the call's task and, for a nested call, the calling one.
    let tasks = tool_tasks(&harness).await;
    let (parent, child) = (&tasks[0], &tasks[1]);
    let parent_end = end_of(&events, "c1");
    assert_eq!(nested_end["taskId"], json!(child.id));
    assert_eq!(nested_end["parentTaskId"], json!(parent.id));
    assert_eq!(parent_end["taskId"], json!(parent.id));
    assert!(parent_end.get("parentTaskId").is_none());
    assert!(snapshot
        .iter()
        .any(|event| event["type"] == "tool_execution_update"
            && event["toolCallId"] == "c1/1"
            && event["parentToolCallId"] == "c1"));
    assert_eq!(live(&harness, &root).await, LiveState::default());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn aborts_nested_calls_with_their_caller() {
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
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    running.wait().await;
    root.abort(ctx(), Default::default()).await.unwrap();
    assert_eq!(
        submission.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Unanswered
    );
    let tasks = tool_tasks(&harness).await;
    assert_eq!(
        status_and_kind(&tasks[1]),
        ("aborted", Some("nested".to_owned()))
    );
    assert_eq!(
        status_and_kind(&tasks[0]),
        ("aborted", Some("model".to_owned()))
    );
    assert_eq!(live(&harness, &root).await, LiveState::default());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn aborts_a_running_nested_call_when_its_caller_throws() {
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
    {
        let running = running.clone();
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let running = running.clone();
                async move {
                    detach(&api, &context, "hang", json!({}), no_args());
                    running.wait().await;
                    Err(pi_durable::Error::msg("caller failed"))
                }
            }),
        );
    }
    let run = run(&setup, [call("batch", "c1"), done()]).await;
    assert_eq!(run.status, SubmissionStatus::Done);
    assert!(result_text(&results(&run.entries)[0]).contains("caller failed"));
    let tasks = tool_tasks(&run.harness).await;
    assert_eq!(status_and_kind(&tasks[1]).0, "aborted");
    run.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reattaches_a_replay_safe_caller_to_the_nested_calls_it_made_before_a_restart() {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    let (echo, echo_runs) = echo_tool();
    add_tool(&setup.registry, echo);
    let blocked = Latch::new();
    let runs = Arc::new(AtomicUsize::new(0));
    {
        let (blocked, runs) = (blocked.clone(), runs.clone());
        let mut batch = tool("batch", move |_, api, context| {
            let (blocked, runs) = (blocked.clone(), runs.clone());
            async move {
                let run = runs.fetch_add(1, Ordering::SeqCst) + 1;
                let first = api
                    .execute_tool("echo", jo(json!({"text": "a"})), &context, no_args())
                    .await?;
                if run == 1 {
                    blocked.set();
                    return aborted(&context).await;
                }
                // A call new to the rerun: its slot, after the reattached one's, is found and finishes.
                let second = api
                    .execute_tool("echo", jo(json!({"text": "b"})), &context, no_args())
                    .await?;
                Ok(result_with_text(&format!(
                    "run {run}: {}, {}",
                    ntext(&first),
                    ntext(&second)
                )))
            }
        });
        batch.replay = Some(Replay::Safe);
        add_tool(&setup.registry, batch);
    }
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open_chat(sqlite(&path).await, &setup).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    blocked.wait().await;
    harness.close(ctx()).await.unwrap();

    let (harness, root) = open_chat(sqlite(&path).await, &setup).await;
    harness.resume().unwrap();
    let settled = harness
        .submission(id, ctx())
        .await
        .unwrap()
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    assert_eq!(echo_runs.load(Ordering::SeqCst), 2);
    assert_eq!(
        result_text(&results(&all_entries(&root).await)[0]),
        "run 2: echo a, echo b"
    );
    let tasks = tool_tasks(&harness).await;
    assert_eq!(
        tasks
            .iter()
            .filter(|task| kind_of(task) == "nested")
            .count(),
        2
    );
    assert_eq!(status_and_kind(&tasks[1]).1.as_deref(), Some("nested"));
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn stops_only_the_wait_when_a_caller_cancels_it_the_call_runs_on_and_its_key_returns_its_result(
) {
    let setup = setup();
    let cancel = AbortController::new();
    let release = Latch::new();
    let attempts: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let retry: Arc<Mutex<Option<NestedToolExecutionResult>>> = Arc::default();
    {
        let (cancel_signal, release) = (cancel.clone(), release.clone());
        add_tool(
            &setup.registry,
            tool("slow", move |_, _, _| {
                let (cancel, release) = (cancel_signal.clone(), release.clone());
                async move {
                    cancel.abort("cancelled");
                    release.wait().await;
                    Ok(result_with_text("slow done"))
                }
            }),
        );
    }
    {
        let (attempts, retry, release, cancel) = (
            attempts.clone(),
            retry.clone(),
            release.clone(),
            cancel.clone(),
        );
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let (attempts, retry, release, cancel) = (
                    attempts.clone(),
                    retry.clone(),
                    release.clone(),
                    cancel.clone(),
                );
                async move {
                    let cancelled = with_abort_signal(cancel.signal(), &context);
                    match api
                        .execute_tool("slow", jo(json!({})), &cancelled, keyed("same"))
                        .await
                    {
                        Ok(_) => attempts.lock().push("first done"),
                        Err(_) => attempts.lock().push("first cancelled"),
                    }
                    release.set();
                    *retry.lock() = Some(
                        api.execute_tool("slow", jo(json!({})), &context, keyed("same"))
                            .await?,
                    );
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    let run = run(&setup, [call("batch", "c1"), done()]).await;
    assert_eq!(*attempts.lock(), ["first cancelled"]);
    let retry = retry.lock().clone().expect("retry result");
    assert!(!retry.is_error);
    assert_eq!(retry.structured_output, Some(json!("slow done")));
    assert_eq!(tool_tasks(&run.harness).await.len(), 2);
    run.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn admits_one_nested_call_for_a_key_used_by_concurrent_calls() {
    let setup = setup();
    let (echo, echo_runs) = echo_tool();
    add_tool(&setup.registry, echo);
    let both: Arc<Mutex<Vec<NestedToolExecutionResult>>> = Arc::default();
    {
        let both = both.clone();
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let both = both.clone();
                async move {
                    let (a, b) = tokio::join!(
                        api.execute_tool("echo", jo(json!({"text": "a"})), &context, keyed("k")),
                        api.execute_tool("echo", jo(json!({"text": "a"})), &context, keyed("k")),
                    );
                    both.lock().extend([a?, b?]);
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    let run = run(&setup, [call("batch", "c1"), done()]).await;
    assert_eq!(echo_runs.load(Ordering::SeqCst), 1);
    assert_eq!(
        both.lock().iter().map(ntext).collect::<Vec<_>>(),
        ["echo a", "echo a"]
    );
    assert_eq!(tool_tasks(&run.harness).await.len(), 2);
    run.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn aborts_left_running_nested_calls_of_a_caller_interrupted_while_it_cleaned_them_up() {
    let (_directory, path) = sqlite_path();
    let setup = setup();
    let running = Latch::new();
    let cleaning = Latch::new();
    let release = Latch::new();
    let hang_runs = Arc::new(AtomicUsize::new(0));
    {
        let (running, cleaning, release, hang_runs) = (
            running.clone(),
            cleaning.clone(),
            release.clone(),
            hang_runs.clone(),
        );
        add_tool(
            &setup.registry,
            tool("hang", move |_, api, context| {
                let (running, cleaning, release, hang_runs) = (
                    running.clone(),
                    cleaning.clone(),
                    release.clone(),
                    hang_runs.clone(),
                );
                async move {
                    hang_runs.fetch_add(1, Ordering::SeqCst);
                    out(&api, "partial\n");
                    api.details(json!({"step": 1}), &context).await?;
                    running.set();
                    let _ = aborted::<()>(&context).await;
                    // The caller's cleanup waits for this abort; hold it there until the Harness closes.
                    cleaning.set();
                    release.wait().await;
                    Err(pi_durable::Error::msg("aborted"))
                }
            }),
        );
    }
    {
        let running = running.clone();
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let running = running.clone();
                async move {
                    detach(&api, &context, "hang", json!({}), no_args());
                    running.wait().await;
                    Ok(result_with_text("returned early"))
                }
            }),
        );
    }
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open_chat(sqlite(&path).await, &setup).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    cleaning.wait().await;
    let closed = {
        let harness = harness.clone();
        tokio::spawn(async move { harness.close(ctx()).await })
    };
    release.set();
    closed.await.unwrap().unwrap();

    let (harness, root) = open_chat(sqlite(&path).await, &setup).await;
    harness.resume().unwrap();
    let settled = harness
        .submission(id, ctx())
        .await
        .unwrap()
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    harness.wait_for_idle(ctx()).await.unwrap();
    // The caller is replay-unsafe: it reports the interruption, and its cleanup aborts the nested call.
    let all = results(&all_entries(&root).await);
    assert_eq!(
        (all[0]["toolCallId"].as_str(), all[0]["isError"].as_bool()),
        (Some("c1"), Some(true))
    );
    assert!(
        result_text(&all[0]).contains("Tool batch was interrupted"),
        "{}",
        result_text(&all[0])
    );
    let tasks = tool_tasks(&harness).await;
    assert_eq!(status_and_kind(&tasks[1]).0, "aborted");
    assert_eq!(hang_runs.load(Ordering::SeqCst), 1);
    assert_eq!(live(&harness, &root).await, LiveState::default());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn aborts_a_nested_call_whose_admission_was_still_committing_when_its_caller_returned() {
    let setup = setup();
    add_tool(&setup.registry, echo_tool().0);
    add_tool(
        &setup.registry,
        tool(
            "hang",
            |_, _, context| async move { aborted(&context).await },
        ),
    );
    add_tool(
        &setup.registry,
        tool("batch", |_, api, context| async move {
            api.execute_tool("echo", jo(json!({"text": "warm"})), &context, keyed("warm"))
                .await?;
            detach(&api, &context, "hang", json!({}), keyed("late"));
            Ok(ToolExecutionResult::default())
        }),
    );
    let run = run(&setup, [call("batch", "c1"), done()]).await;
    assert_eq!(run.status, SubmissionStatus::Done);
    let tasks = tool_tasks(&run.harness).await;
    let late = tasks
        .iter()
        .find(|task| task.input["kind"] == "nested" && task.input["call"]["name"] == "hang")
        .expect("late nested task");
    assert_eq!(status_and_kind(late).0, "aborted");
    assert_eq!(live(&run.harness, &run.root).await, LiveState::default());
    run.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn aborts_every_left_running_nested_call_before_waiting_for_any() {
    let setup = setup();
    let b_aborted = Latch::new();
    let (started_a, started_b) = (Latch::new(), Latch::new());
    // A only stops once B was told to stop.
    {
        let (started_a, b_aborted) = (started_a.clone(), b_aborted.clone());
        add_tool(
            &setup.registry,
            tool("a", move |_, _, _| {
                let (started_a, b_aborted) = (started_a.clone(), b_aborted.clone());
                async move {
                    started_a.set();
                    b_aborted.wait().await;
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    {
        let (started_b, b_aborted) = (started_b.clone(), b_aborted.clone());
        add_tool(
            &setup.registry,
            tool("b", move |_, _, context| {
                let (started_b, b_aborted) = (started_b.clone(), b_aborted.clone());
                async move {
                    started_b.set();
                    let _ = aborted::<()>(&context).await;
                    b_aborted.set();
                    Err(pi_durable::Error::msg("aborted"))
                }
            }),
        );
    }
    {
        let (started_a, started_b) = (started_a.clone(), started_b.clone());
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let (started_a, started_b) = (started_a.clone(), started_b.clone());
                async move {
                    detach(&api, &context, "a", json!({}), keyed("a"));
                    detach(&api, &context, "b", json!({}), keyed("b"));
                    started_a.wait().await;
                    started_b.wait().await;
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    let run = run(&setup, [call("batch", "c1"), done()]).await;
    assert_eq!(run.status, SubmissionStatus::Done);
    let nested = nested_only(&run.harness).await;
    assert_eq!(nested.len(), 2);
    assert!(nested
        .iter()
        .all(|task| matches!(task.state, TaskState::Terminal { .. })));
    run.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn rejects_explicit_keys_that_are_empty_have_a_slash_are_proto_or_are_positive_integers() {
    let setup = setup();
    add_tool(&setup.registry, echo_tool().0);
    let errors: Arc<Mutex<Vec<String>>> = Arc::default();
    {
        let errors = errors.clone();
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let errors = errors.clone();
                async move {
                    for key in ["", "a/b", "__proto__", "7"] {
                        if let Err(error) = api
                            .execute_tool("echo", jo(json!({})), &context, keyed(key))
                            .await
                        {
                            errors.lock().push(error.to_string());
                        }
                    }
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    let run = run(&setup, [call("batch", "c1"), done()]).await;
    let rule = "must be non-empty, without \"/\", not \"__proto__\", and not a positive integer";
    assert_eq!(
        *errors.lock(),
        [
            format!("Nested call key \"\" {rule}"),
            format!("Nested call key \"a/b\" {rule}"),
            format!("Nested call key \"__proto__\" {rule}"),
            format!("Nested call key \"7\" {rule}"),
        ]
    );
    run.harness.close(ctx()).await.unwrap();
}

fn tool_events(events: &Arc<Mutex<Vec<Value>>>) -> Vec<(String, String, Option<String>)> {
    events
        .lock()
        .iter()
        .filter(|event| {
            event["type"] == "tool_execution_start" || event["type"] == "tool_execution_end"
        })
        .map(|event| {
            (
                event["type"].as_str().unwrap().to_owned(),
                event["toolCallId"].as_str().unwrap().to_owned(),
                event["parentToolCallId"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

fn event(kind: &str, call: &str, parent: Option<&str>) -> (String, String, Option<String>) {
    (kind.to_owned(), call.to_owned(), parent.map(str::to_owned))
}

#[tokio::test]
async fn runs_nested_calls_of_nested_calls_and_ends_them_children_first() {
    let setup = setup();
    add_tool(&setup.registry, echo_tool().0);
    add_tool(
        &setup.registry,
        tool("inner", |_, api, context| async move {
            let result = api
                .execute_tool("echo", jo(json!({"text": "deep"})), &context, keyed("x"))
                .await?;
            Ok(result_with_text(&ntext(&result)))
        }),
    );
    add_tool(
        &setup.registry,
        tool("outer", |_, api, context| async move {
            let result = api
                .execute_tool("inner", jo(json!({})), &context, no_args())
                .await?;
            Ok(result_with_text(&ntext(&result)))
        }),
    );
    setup.faux.respond([call("outer", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let (stream, events) = collect_events(&root).await;
    go(&root).await;
    harness.wait_for_idle(ctx()).await.unwrap();
    stream.stop().await;
    assert_eq!(
        result_text(&results(&all_entries(&root).await)[0]),
        "echo deep"
    );
    let tasks = tool_tasks(&harness).await;
    let (outer, inner, deep) = (&tasks[0], &tasks[1], &tasks[2]);
    assert_eq!((inner.owner, deep.owner), (Some(outer.id), Some(inner.id)));
    assert_eq!(
        tool_events(&events),
        [
            event("tool_execution_start", "c1", None),
            event("tool_execution_start", "c1/1", Some("c1")),
            event("tool_execution_start", "c1/1/x", Some("c1/1")),
            event("tool_execution_end", "c1/1/x", Some("c1/1")),
            event("tool_execution_end", "c1/1", Some("c1")),
            event("tool_execution_end", "c1", None),
        ]
    );
    assert_eq!(live(&harness, &root).await, LiveState::default());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reports_the_output_of_several_running_nested_calls_and_shows_them_to_a_late_subscriber() {
    let setup = setup();
    let release = Latch::new();
    let running = [Latch::new(), Latch::new()];
    let wrote = [Latch::new(), Latch::new()];
    {
        let (release, running, wrote) = (release.clone(), running.clone(), wrote.clone());
        add_tool(
            &setup.registry,
            tool("slow", move |args, api, context| {
                let (release, running, wrote) = (release.clone(), running.clone(), wrote.clone());
                async move {
                    let name = args["text"].as_str().unwrap().to_owned();
                    let index = if name == "one" { 0 } else { 1 };
                    running[index].set();
                    wrote[index].wait().await;
                    out(&api, &format!("{name}\n"));
                    api.details(json!({"name": name}), &context).await?;
                    release.wait().await;
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    add_tool(
        &setup.registry,
        tool("batch", |_, api, context| async move {
            let (a, b) = tokio::join!(
                api.execute_tool("slow", jo(json!({"text": "one"})), &context, no_args()),
                api.execute_tool("slow", jo(json!({"text": "two"})), &context, no_args()),
            );
            a?;
            b?;
            Ok(ToolExecutionResult::default())
        }),
    );
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    running[0].wait().await;
    running[1].wait().await;
    let stream = root.watch_events(ctx()).await.unwrap();
    let initial: Vec<(String, String)> = stream.snapshot["nestedTools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|slot| {
            (
                slot["callId"].as_str().unwrap().to_owned(),
                slot["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        initial,
        [
            ("c1/1".to_owned(), "running".to_owned()),
            ("c1/2".to_owned(), "running".to_owned())
        ]
    );
    let updates: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    {
        let updates = updates.clone();
        stream
            .start(move |batch, _| {
                let updates = updates.clone();
                Box::pin(async move {
                    for event in batch {
                        if event["type"] == "tool_execution_update" && event.get("output").is_some()
                        {
                            updates.lock().push((
                                event["toolCallId"].as_str().unwrap().to_owned(),
                                event["output"].clone(),
                            ));
                        }
                    }
                    Ok(())
                })
            })
            .unwrap();
    }
    // The second slot writes first, so a wrong slot index in the update path would show.
    wrote[1].set();
    wait_for(|| {
        let updates = updates.clone();
        async move { updates.lock().len() == 1 }
    })
    .await;
    wrote[0].set();
    wait_for(|| {
        let updates = updates.clone();
        async move { updates.lock().len() == 2 }
    })
    .await;
    release.set();
    submission.wait(ctx()).await.unwrap();
    stream.stop().await;
    assert_eq!(
        *updates.lock(),
        [
            ("c1/2".to_owned(), json!({"set": "two\n"})),
            ("c1/1".to_owned(), json!({"set": "one\n"}))
        ]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn commits_only_the_status_of_a_nested_call_made_with_progress_false_and_keeps_its_output_in_the_result(
) {
    let setup = setup();
    let running = Latch::new();
    let release = Latch::new();
    {
        let (running, release) = (running.clone(), release.clone());
        add_tool(
            &setup.registry,
            tool("chatty", move |_, api, context| {
                let (running, release) = (running.clone(), release.clone());
                async move {
                    out(&api, "line\n");
                    api.diagnostic(ToolDiagnostic {
                        severity: "info".into(),
                        message: "note".into(),
                        code: None,
                    })?;
                    api.details(json!({"step": 1}), &context).await?;
                    running.set();
                    release.wait().await;
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    let result: Arc<Mutex<Option<NestedToolExecutionResult>>> = Arc::default();
    {
        let result = result.clone();
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let result = result.clone();
                async move {
                    let options = ExecuteToolOptions {
                        key: None,
                        progress: Some(false),
                    };
                    *result.lock() = Some(
                        api.execute_tool("chatty", jo(json!({})), &context, options)
                            .await?,
                    );
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    // `details()` resolved before this, so a progress commit would have landed already.
    running.wait().await;
    let slots = live(&harness, &root)
        .await
        .nested_tools
        .expect("nested tools");
    let slot = &slots[0];
    assert_eq!(slot.call_id, "c1/1");
    assert_eq!(slot.parent_call_id.as_deref(), Some("c1"));
    assert_eq!(
        (slot.name.as_str(), slot.status.as_str()),
        ("chatty", "running")
    );
    assert_eq!(slot.arguments, Some(jo(json!({}))));
    assert!(slot.parent_task_id.is_some() && slot.task_id.is_some());
    assert!(
        slot.output.is_none() && slot.details.is_none() && slot.diagnostics.is_none(),
        "{slot:?}"
    );
    release.set();
    submission.wait(ctx()).await.unwrap();
    let result = result.lock().clone().expect("result");
    assert_eq!(result.structured_output, Some(json!("line\n")));
    assert_eq!(result.details, Some(json!({"step": 1})));
    assert_eq!(
        result.diagnostics,
        [ToolDiagnostic {
            severity: "info".into(),
            message: "note".into(),
            code: None
        }]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn loses_the_running_output_of_a_nested_call_made_with_progress_false_when_it_is_aborted() {
    let setup = setup();
    let running = Latch::new();
    {
        let running = running.clone();
        add_tool(
            &setup.registry,
            tool("chatty", move |_, api, context| {
                let running = running.clone();
                async move {
                    out(&api, "line\n");
                    api.diagnostic(ToolDiagnostic {
                        severity: "info".into(),
                        message: "note".into(),
                        code: None,
                    })?;
                    api.details(json!({"step": 1}), &context).await?;
                    running.set();
                    aborted(&context).await
                }
            }),
        );
    }
    {
        let running = running.clone();
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let running = running.clone();
                async move {
                    detach(
                        &api,
                        &context,
                        "chatty",
                        json!({}),
                        ExecuteToolOptions {
                            key: None,
                            progress: Some(false),
                        },
                    );
                    running.wait().await;
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let (stream, events) = collect_events(&root).await;
    go(&root).await;
    harness.wait_for_idle(ctx()).await.unwrap();
    stream.stop().await;
    // The abort's result is built from the slot, which never got the output.
    let result = end_of(&events, "c1/1")["result"].clone();
    assert_eq!(result["isError"], true);
    assert!(result.get("structuredOutput").is_none(), "{result}");
    assert!(result.get("details").is_none(), "{result}");
    let codes: Vec<&str> = result["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["code"].as_str())
        .collect();
    assert_eq!(codes, ["aborted"]);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn shows_a_nested_calls_arguments_in_its_slot_as_made_then_unbounded_as_it_runs_with_them() {
    let setup = setup();
    let hook_entered = Latch::new();
    let hook_release = Latch::new();
    let running = Latch::new();
    let release = Latch::new();
    let large = "x".repeat(64 * 1024);
    {
        let (running, release) = (running.clone(), release.clone());
        add_tool(
            &setup.registry,
            tool("slow", move |_, _, _| {
                let (running, release) = (running.clone(), release.clone());
                async move {
                    running.set();
                    release.wait().await;
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    {
        let (hook_entered, hook_release, large) =
            (hook_entered.clone(), hook_release.clone(), large.clone());
        add_tool_hooks(
            &setup.registry,
            FnToolHooks::new().before(move |call, _, _| {
                let (hook_entered, hook_release, large) =
                    (hook_entered.clone(), hook_release.clone(), large.clone());
                async move {
                    if call.parent.is_none() {
                        return Ok(None);
                    }
                    hook_entered.set();
                    hook_release.wait().await;
                    Ok(Some(BeforeToolDecision {
                        arguments: Some(jo(json!({"text": large}))),
                        ..Default::default()
                    }))
                }
            }),
        );
    }
    add_tool(
        &setup.registry,
        tool("batch", |_, api, context| async move {
            api.execute_tool("slow", jo(json!({"text": "asked"})), &context, no_args())
                .await?;
            Ok(ToolExecutionResult::default())
        }),
    );
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let (stream, events) = collect_events(&root).await;
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    hook_entered.wait().await;
    let slot = live(&harness, &root).await.nested_tools.unwrap().remove(0);
    assert_eq!(slot.status, "pending");
    assert_eq!(slot.arguments, Some(jo(json!({"text": "asked"}))));
    hook_release.set();
    running.wait().await;
    let slot = live(&harness, &root).await.nested_tools.unwrap().remove(0);
    assert_eq!(slot.status, "running");
    assert_eq!(slot.arguments, Some(jo(json!({"text": large}))));
    release.set();
    submission.wait(ctx()).await.unwrap();
    harness.wait_for_idle(ctx()).await.unwrap();
    stream.stop().await;
    // The start event carries the arguments the call runs with; the task input keeps the ones it was made with.
    let start = events
        .lock()
        .iter()
        .find(|event| event["type"] == "tool_execution_start" && event["toolCallId"] == "c1/1")
        .cloned()
        .expect("start event");
    assert_eq!(start["args"], json!({"text": large}));
    let nested = nested_only(&harness).await;
    assert_eq!(
        nested[0].input["call"]["arguments"],
        json!({"text": "asked"})
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn finds_each_nested_calls_slot_after_slots_in_the_middle_were_removed() {
    let setup = setup();
    add_tool(&setup.registry, echo_tool().0);
    add_tool(
        &setup.registry,
        tool("inner", |_, api, context| async move {
            api.execute_tool("echo", jo(json!({"text": "m1"})), &context, no_args())
                .await?;
            api.execute_tool("echo", jo(json!({"text": "m2"})), &context, no_args())
                .await?;
            Ok(ToolExecutionResult::default())
        }),
    );
    let before = Latch::new();
    let checked = Latch::new();
    let slots: Arc<Mutex<Vec<pi_durable::harness::live::ToolSlot>>> = Arc::default();
    {
        let (before, checked, slots) = (before.clone(), checked.clone(), slots.clone());
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let (before, checked, slots) = (before.clone(), checked.clone(), slots.clone());
                async move {
                    api.execute_tool("echo", jo(json!({"text": "n1"})), &context, no_args())
                        .await?;
                    // n2 makes m1 and m2 and settles, which removes them from between n2 and n3.
                    api.execute_tool("inner", jo(json!({})), &context, no_args())
                        .await?;
                    api.execute_tool("echo", jo(json!({"text": "n3"})), &context, no_args())
                        .await?;
                    api.execute_tool("echo", jo(json!({"text": "n4"})), &context, no_args())
                        .await?;
                    let state = api
                        .runtime()
                        .snapshot_as::<LiveState>(live_doc(), api.conversation_id, &context)
                        .await?;
                    *slots.lock() = state
                        .and_then(|state| state.nested_tools)
                        .unwrap_or_default();
                    before.set();
                    checked.wait().await;
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    before.wait().await;
    let slots = slots.lock().clone();
    assert_eq!(
        slot_view(&slots),
        ["c1/1", "c1/2", "c1/3", "c1/4"].map(|id| (id.to_owned(), "done".to_owned()))
    );
    for slot in &slots {
        let summary = slot.summary.as_ref().expect("summary");
        assert!(
            !summary.is_error
                && summary.duration_ms.is_some()
                && summary.usage.is_none()
                && summary.error.is_none()
        );
    }
    checked.set();
    submission.wait(ctx()).await.unwrap();
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn gives_callers_a_result_with_its_task_id_and_only_diagnostics_for_a_nested_call_the_scheduler_faulted(
) {
    let setup = setup();
    add_tool(&setup.registry, echo_tool().0);
    // A throwing after_tool for the nested call fails its result commit's phase, so the task faults and stores no result.
    add_tool_hooks(
        &setup.registry,
        FnToolHooks::new().after(|call, _result, _, _| async move {
            if call.parent.is_some() {
                return Err(pi_durable::Error::msg("result commit failed"));
            }
            Ok(None)
        }),
    );
    let result: Arc<Mutex<Option<NestedToolExecutionResult>>> = Arc::default();
    {
        let result = result.clone();
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let result = result.clone();
                async move {
                    *result.lock() = Some(
                        api.execute_tool("echo", jo(json!({"text": "a"})), &context, no_args())
                            .await?,
                    );
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    go(&root).await;
    let tasks = tool_tasks(&harness).await;
    assert_eq!(status_and_kind(&tasks[1]).0, "faulted");
    let result = result.lock().clone().expect("result");
    assert_eq!(result.task_id, tasks[1].id);
    assert!(result.is_error);
    assert!(
        result.structured_output.is_none()
            && result.details.is_none()
            && result.duration_ms.is_none()
    );
    assert_eq!(result.diagnostics.len(), 1);
    assert_eq!(
        (
            result.diagnostics[0].severity.as_str(),
            result.diagnostics[0].code.as_deref()
        ),
        ("error", Some("faulted"))
    );
    assert!(
        result.diagnostics[0].message.contains("Tool echo failed"),
        "{}",
        result.diagnostics[0].message
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn gives_callers_what_a_schema_less_tool_streamed_before_it_threw() {
    let setup = setup();
    add_tool(
        &setup.registry,
        tool("fails", |_, api, _| async move {
            out(&api, "half way\n");
            Err(pi_durable::Error::msg("broke"))
        }),
    );
    let result: Arc<Mutex<Option<NestedToolExecutionResult>>> = Arc::default();
    {
        let result = result.clone();
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let result = result.clone();
                async move {
                    *result.lock() = Some(
                        api.execute_tool("fails", jo(json!({})), &context, no_args())
                            .await?,
                    );
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    let run = run(&setup, [call("batch", "c1"), done()]).await;
    let result = result.lock().clone().expect("result");
    assert!(result.is_error);
    assert_eq!(result.structured_output, Some(json!("half way\n")));
    assert_eq!(
        (
            result.diagnostics[0].code.as_deref(),
            result.diagnostics[0].message.as_str()
        ),
        (Some("tool_error"), "broke")
    );
    run.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn shows_a_finished_nested_call_as_a_done_slot_with_its_summary_until_its_caller_settles() {
    let setup = setup();
    let release = Latch::new();
    let checked = Latch::new();
    // Diagnostics win over output for the error text, which is cut to 500 characters.
    add_tool(
        &setup.registry,
        tool("verbose", |_, _, _| async {
            Ok(ToolExecutionResult {
                output: Some(vec![text_item("ignored")]),
                is_error: Some(true),
                diagnostics: Some(vec![ToolDiagnostic {
                    severity: "error".into(),
                    message: "e".repeat(600),
                    code: None,
                }]),
                ..Default::default()
            })
        }),
    );
    let usage = json!({
        "input": 1, "output": 2, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 3,
        "cost": {"input": 0.1, "output": 0.2, "cacheRead": 0, "cacheWrite": 0, "total": 0.3}
    });
    add_tool(&setup.registry, echo_tool().0);
    {
        let usage = usage.clone();
        add_tool(
            &setup.registry,
            tool("paid", move |_, _, _| {
                let usage = usage.clone();
                async move {
                    Ok(ToolExecutionResult {
                        usage: Some(usage),
                        ..Default::default()
                    })
                }
            }),
        );
    }
    // An error with mixed content: programs get the list, the summary its text.
    add_tool(
        &setup.registry,
        tool("broken", |_, _, _| async {
            Ok(ToolExecutionResult {
                output: Some(vec![
                    text_item("bad image"),
                    json!({"type": "image", "data": "AAAA", "mimeType": "image/png"}),
                ]),
                is_error: Some(true),
                ..Default::default()
            })
        }),
    );
    {
        let (release, checked) = (release.clone(), checked.clone());
        add_tool(
            &setup.registry,
            tool("batch", move |_, api, context| {
                let (release, checked) = (release.clone(), checked.clone());
                async move {
                    api.execute_tool("echo", jo(json!({"text": "a"})), &context, no_args())
                        .await?;
                    api.execute_tool("missing", jo(json!({})), &context, no_args())
                        .await?;
                    api.execute_tool("paid", jo(json!({})), &context, no_args())
                        .await?;
                    api.execute_tool("broken", jo(json!({})), &context, no_args())
                        .await?;
                    api.execute_tool("verbose", jo(json!({})), &context, no_args())
                        .await?;
                    checked.set();
                    release.wait().await;
                    Ok(ToolExecutionResult::default())
                }
            }),
        );
    }
    setup.faux.respond([call("batch", "c1"), done()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    checked.wait().await;
    let slots = live(&harness, &root)
        .await
        .nested_tools
        .expect("nested tools");
    assert_eq!(slots.len(), 5);
    assert!(slots.iter().all(|slot| slot.status == "done"));
    assert_eq!(
        slots
            .iter()
            .map(|slot| slot.call_id.as_str())
            .collect::<Vec<_>>(),
        ["c1/1", "c1/2", "c1/3", "c1/4", "c1/5"]
    );
    let summary = |index: usize| slots[index].summary.clone().expect("summary");
    let s1 = summary(0);
    assert!(!s1.is_error && s1.duration_ms.is_some() && s1.usage.is_none() && s1.error.is_none());
    let s2 = summary(1);
    assert!(s2.is_error && s2.duration_ms.is_none() && s2.usage.is_none());
    assert_eq!(s2.error.as_deref(), Some("Tool missing is not available"));
    let s3 = summary(2);
    assert!(!s3.is_error && s3.duration_ms.is_some() && s3.error.is_none());
    assert_eq!(s3.usage, Some(usage));
    let s4 = summary(3);
    assert!(s4.is_error && s4.duration_ms.is_some() && s4.usage.is_none());
    assert_eq!(s4.error.as_deref(), Some("bad image"));
    let s5 = summary(4);
    assert!(s5.is_error && s5.duration_ms.is_some() && s5.usage.is_none());
    assert_eq!(s5.error, Some("e".repeat(500)));
    release.set();
    submission.wait(ctx()).await.unwrap();
    assert_eq!(live(&harness, &root).await, LiveState::default());
    harness.close(ctx()).await.unwrap();
}

#[test]
fn migrates_version_1_tool_task_input_to_a_model_issued_call() {
    let migrate = tool_task().definition.migrate.clone().expect("migrate");
    let (input, checkpoint) = migrate(
        &json!({"assistant": 3, "callId": "c1"}),
        &json!({"phase": "call"}),
        1,
    )
    .unwrap();
    assert_eq!(
        input,
        json!({"kind": "model", "assistant": 3, "callId": "c1"})
    );
    assert_eq!(checkpoint, json!({"phase": "call"}));
}

mod version_1_records {
    use super::*;

    /// Store a live tool task for call `c1` of an assistant entry, close, and rewrite its record as version 1 stored it:
    /// `{ assistant, callId }` input at version 1, with `checkpoint`. Returns the storage path and the task ID.
    async fn store_version_1(
        setup: &Setup,
        checkpoint: Value,
    ) -> (
        tempfile::TempDir,
        std::path::PathBuf,
        pi_durable::ids::TaskId,
    ) {
        let (directory, path) = sqlite_path();
        // No resume, so the Harness never starts scheduling and the task stays pending.
        let (harness, root) = open_chat(sqlite(&path).await, setup).await;
        let id = root
            .commit(
                move |tx: Tx| async move {
                    let mut draft = EntryDraft::new(pi_durable::entries::ASSISTANT_ENTRY_KIND);
                    draft.model = Some(vec![call_text("echo", "old", "c1")]);
                    let entry = tx
                        .append_entry(pi_durable::ids::ROOT_CONVERSATION_ID, draft)
                        .await?;
                    tx.create_task(
                        tool_task(),
                        json!({"kind": "model", "assistant": entry.id, "callId": "c1"}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await
                },
                ctx(),
            )
            .await
            .unwrap();
        harness.close(ctx()).await.unwrap();
        let storage = sqlite(&path).await;
        let record = storage.task(id, ctx()).await.unwrap().expect("task");
        let mut input = record.input.clone();
        input.as_object_mut().unwrap().remove("kind");
        let state = TaskState::Pending { checkpoint };
        storage
            .commit(
                &[StorageWrite::Task {
                    value: TaskRecord {
                        version: 1,
                        input,
                        state,
                        ..record
                    },
                }],
                ctx(),
            )
            .await
            .unwrap();
        storage.close(ctx()).await.unwrap();
        (directory, path, id)
    }

    #[tokio::test]
    async fn migrates_a_pending_version_1_task_and_runs_it_as_a_model_issued_call() {
        let setup = setup();
        let (echo, echo_runs) = echo_tool();
        add_tool(&setup.registry, echo);
        let (_directory, path, id) = store_version_1(&setup, json!({"phase": "call"})).await;
        let (harness, root) = open_chat(sqlite(&path).await, &setup).await;
        assert_eq!(
            harness.get_task(id, ctx()).await.unwrap().unwrap().version,
            1
        );
        harness.resume().unwrap();
        let settled = harness.wait_for_task(id, ctx()).await.unwrap();
        assert_eq!(settled.version, 2);
        assert_eq!(settled.input["kind"], "model");
        assert_eq!(settled.input["callId"], "c1");
        assert_eq!(
            status_and_kind(&settled),
            ("completed", Some("model".to_owned()))
        );
        assert_eq!(echo_runs.load(Ordering::SeqCst), 1);
        let all = results(&all_entries(&root).await);
        assert_eq!(
            (all[0]["toolCallId"].as_str().unwrap(), result_text(&all[0])),
            ("c1", "echo old".to_owned())
        );
        harness.close(ctx()).await.unwrap();
    }

    #[tokio::test]
    async fn migrates_a_version_1_task_interrupted_after_intent_and_settles_it_interrupted() {
        let setup = setup();
        let (echo, echo_runs) = echo_tool();
        add_tool(&setup.registry, echo);
        let intent = json!({"phase": "execute", "arguments": {"text": "old"}, "replay": "unsafe"});
        let (_directory, path, id) = store_version_1(&setup, intent).await;
        let (harness, root) = open_chat(sqlite(&path).await, &setup).await;
        harness.resume().unwrap();
        let settled = harness.wait_for_task(id, ctx()).await.unwrap();
        assert_eq!(settled.version, 2);
        assert_eq!(
            status_and_kind(&settled),
            ("failed", Some("model".to_owned()))
        );
        assert_eq!(echo_runs.load(Ordering::SeqCst), 0);
        let all = results(&all_entries(&root).await);
        assert_eq!(
            (
                all[0]["toolCallId"].as_str().unwrap(),
                all[0]["isError"].as_bool().unwrap()
            ),
            ("c1", true)
        );
        assert!(
            result_text(&all[0]).contains("Tool echo was interrupted"),
            "{}",
            result_text(&all[0])
        );
        harness.close(ctx()).await.unwrap();
    }
}
