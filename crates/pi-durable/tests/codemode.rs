//! Port of `test/codemode.test.ts`: the durable code mode tool (replay, divergence checks, journal, output).
//!
//! Differences from the TypeScript suite:
//! - Restarts reuse one `ControlledStorage` (`MemoryStorage` underneath, `reopen()` after `close()`) instead of a
//!   SQLite file.
//! - The environment is a `LocalEnv` wrapper (`HookedEnv`) returned through `EnvHandle`; the harness's
//!   `ExecutionEnv` is a marker trait in this port.
//! - Not ported: nothing of this file is skipped. The `constrainedSampling` assertion of `codemode-describe` is the
//!   only JS-only piece (see `codemode_describe.rs`).

mod codemode_support;
mod harness_support;
mod support;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use codemode_support::*;
use harness_support::*;
use parking_lot::Mutex;
use pi_chord::context::Context;
use pi_durable::codemode::docs::{JournalState, RunState};
use pi_durable::codemode::{
    codemode_journal_doc, codemode_run_doc, create_codemode_tool, CodemodeGlobal,
    CodemodeNamespace, CodemodeToolDetails, CodemodeToolOptions,
};
use pi_durable::harness::docs::update_doc;
use pi_durable::harness::{
    tool_hook, Extension, Harness, HookApi, SubmissionDraft, ToolExecutionResult, ToolHookCall,
    ToolHooks, ToolRegistration,
};
use pi_durable::ids::TaskId;
use pi_durable::types::{CommitChange, DocumentCommitChange, TaskOutcome, TaskState};
use pi_durable::{Error, Result};
use serde_json::{json, Value};

async fn edit_run(
    harness: &Harness,
    task: TaskId,
    change: impl FnOnce(&mut RunState) + Send + 'static,
) {
    harness
        .commit(
            move |tx| async move {
                update_doc::<RunState, _>(&tx, codemode_run_doc(), task, change).await
            },
            ctx(),
        )
        .await
        .unwrap();
}

async fn edit_journal(
    harness: &Harness,
    task: TaskId,
    change: impl FnOnce(&mut JournalState) + Send + 'static,
) {
    harness
        .commit(
            move |tx| async move {
                update_doc::<JournalState, _>(&tx, codemode_journal_doc(), task, change).await
            },
            ctx(),
        )
        .await
        .unwrap();
}

async fn journal_of(harness: &Harness, task: TaskId) -> Option<JournalState> {
    harness
        .session()
        .snapshot_as::<JournalState>(codemode_journal_doc(), task, ctx())
        .await
        .unwrap()
}

async fn run_of(harness: &Harness, task: TaskId) -> Option<RunState> {
    harness
        .session()
        .snapshot_as::<RunState>(codemode_run_doc(), task, ctx())
        .await
        .unwrap()
}

fn next_global(counter: Arc<AtomicU64>) -> CodemodeGlobal {
    CodemodeGlobal::new("next", move |_, _, _| {
        let counter = counter.clone();
        async move { Ok(Some(json!(counter.fetch_add(1, Ordering::SeqCst) + 1))) }
    })
}

/// Submit "go" to a fresh chat of `chat` over `storage` and wait for the answer.
async fn run_once(
    chat: &Chat,
    responses: Vec<Value>,
) -> (Harness, pi_durable::harness::Conversation) {
    chat.setup.faux.respond(responses);
    let (harness, root) = open_with(storage(), &chat.setup, None).await;
    harness.resume().unwrap();
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    (harness, root)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runs_a_script_that_calls_tools_as_nested_calls_and_journals_each_result_before_delivering_it(
) {
    let chat = codemode_chat(vec![], vec![]);
    chat.holds.block.store(false, Ordering::SeqCst);
    let (harness, root) = run_once(
        &chat,
        vec![
            script(r#"const a = await tools.echo({ text: "a" }); const b = await tools.echo({ text: "b" }); return [a, b];"#),
            done(),
        ],
    )
    .await;
    let result = result_text(&root).await;
    assert_eq!(
        (result.text.as_str(), result.is_error),
        (r#"["echo a","echo b"]"#, false)
    );
    assert_eq!(nested_count(&harness).await, 2);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resumes_a_script_after_a_restart_without_running_its_finished_calls_again() {
    let chat = codemode_chat(vec![], vec![]);
    let restarted = restart(
        &chat,
        r#"const a = await tools.echo({ text: "a" });
        const held = await tools.hold({ id: 1 });
        const b = await tools.echo({ text: "b" });
        return [a, held, b, Date.now() > 0];"#,
        noop(),
        noop(),
    )
    .await;
    assert_eq!(
        restarted.result.text,
        r#"["echo a","held 1","echo b",true]"#
    );
    assert!(!restarted.result.is_error);
    assert_eq!(
        chat.echo_counts(),
        BTreeMap::from([("a".to_owned(), 1), ("b".to_owned(), 1)])
    );
    // The VM ran twice; hold, replay-safe, reran once after the restart.
    assert_eq!(chat.starts(), 2);
    assert_eq!(chat.runs(), 2);
    restarted.harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replays_results_in_the_order_they_arrived_not_the_order_the_calls_were_made() {
    let chat = codemode_chat(vec![], vec![]);
    let code = r#"const order = [];
        await Promise.all([tools.slow({ id: 1 }).then(() => order.push(1)), tools.slow({ id: 2 }).then(() => order.push(2))]);
        await tools.echo({ text: order.join(",") });
        await tools.hold({});
        return order;"#;
    // 2 finishes first, then 1.
    chat.slows.release(2);
    let slows = chat.slows.clone();
    tokio::spawn(async move {
        while !slows.finished.lock().contains(&2) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        slows.release(1);
    });
    let restarted = restart(&chat, code, noop(), noop()).await;
    assert_eq!(restarted.result.text, "[2,1]");
    assert_eq!(chat.echo_counts(), BTreeMap::from([("2,1".to_owned(), 1)]));
    restarted.harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn journals_globals_with_their_results_and_hands_a_replay_the_recorded_ones() {
    let counter = Arc::new(AtomicU64::new(0));
    let chat = codemode_chat(vec![next_global(counter.clone())], vec![]);
    let restarted = restart(
        &chat,
        "const n = await next(); await tools.hold({}); return [n, await next()];",
        noop(),
        noop(),
    )
    .await;
    // The first next() ran once and was replayed from the journal; the second ran after the restart.
    assert_eq!(restarted.result.text, "[1,2]");
    assert_eq!(counter.load(Ordering::SeqCst), 2);
    restarted.harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keeps_the_scripts_clock_and_randomness_across_a_restart() {
    let chat = codemode_chat(vec![], vec![]);
    let restarted = restart(
        &chat,
        r#"const before = [Date.now(), Math.random()];
        await tools.hold({});
        await tools.echo({ text: String(before[0]) + "/" + String(before[1]) });
        return "ok";"#,
        noop(),
        noop(),
    )
    .await;
    assert_eq!(restarted.result.text, "ok");
    // One echo: the same arguments, so the rerun admitted no second call.
    assert_eq!(
        chat.echo_counts().values().copied().collect::<Vec<_>>(),
        vec![1]
    );
    restarted.harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ends_the_call_when_a_resumed_script_made_a_different_number_of_calls_than_before() {
    let chat = codemode_chat(vec![], vec![]);
    let restarted = restart(
        &chat,
        r#"await tools.echo({ text: "a" }); await tools.hold({});"#,
        step(|harness, task| async move {
            edit_journal(&harness, task, |journal| {
                journal.entries[0].issued_after = Some(7)
            })
            .await;
        }),
        noop(),
    )
    .await;
    assert!(restarted.result.is_error);
    assert!(
        restarted
            .result
            .text
            .contains("after result 1 it had made 2 calls, where it had made 7"),
        "{}",
        restarted.result.text
    );
    restarted.harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ends_the_call_at_once_when_a_resumed_script_waits_without_making_a_call_it_made_before() {
    let chat = codemode_chat(vec![], vec![]);
    let restarted = restart(
        &chat,
        r#"await tools.echo({ text: "a" }); await tools.hold({});"#,
        step(|harness, task| async move {
            edit_journal(&harness, task, |journal| journal.entries[0].id = 99).await;
        }),
        noop(),
    )
    .await;
    assert!(restarted.result.is_error);
    assert!(
        restarted
            .result
            .text
            .contains("it waits without making call 99"),
        "{}",
        restarted.result.text
    );
    // hold, admitted before the restart, resumed on its own; no call was admitted by the replay.
    assert_eq!(nested_count(&restarted.harness).await, 2);
    restarted.harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ends_the_call_when_a_resumed_script_calls_a_global_with_other_arguments() {
    let chat = codemode_chat(
        vec![CodemodeGlobal::new("next", |_, _, _| async {
            Ok(Some(json!(1)))
        })],
        vec![],
    );
    let restarted = restart(
        &chat,
        "await next(); await tools.hold({});",
        step(|harness, task| async move {
            edit_journal(&harness, task, |journal| {
                journal.entries[0].global.as_mut().unwrap().args = Some(json!("other"));
            })
            .await;
        }),
        noop(),
    )
    .await;
    assert!(restarted.result.is_error);
    assert!(
        restarted.result.text.contains("call 1 is next"),
        "{}",
        restarted.result.text
    );
    restarted.harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn admits_no_call_of_a_diverging_replay_even_one_the_script_never_made_before() {
    let chat = codemode_chat(vec![], vec![]);
    // With k set, the replay makes three extra calls after result 1, which the live run did not make; the count in
    // result 1's acknowledgment shows the divergence only after they were issued.
    let restarted = restart(
        &chat,
        r#"await tools.echo({ text: "a" });
        const extra = load("k") ?? 0;
        for (let i = 0; i < extra; i++) tools.echo({ text: "extra" + i });
        await tools.hold({});"#,
        step(|harness, task| async move {
            edit_run(&harness, task, |run| {
                run.start.as_mut().unwrap().store = BTreeMap::from([("k".to_owned(), json!(3))]);
            })
            .await;
        }),
        step(|harness, task| async move {
            wait_until(|| {
                let harness = harness.clone();
                async move {
                    journal_of(&harness, task)
                        .await
                        .is_some_and(|j| j.entries.first().and_then(|e| e.issued_after) == Some(2))
                }
            })
            .await;
        }),
    )
    .await;
    assert!(restarted.result.is_error);
    assert!(
        restarted
            .result
            .text
            .contains("after result 1 it had made 5 calls, where it had made 2"),
        "{}",
        restarted.result.text
    );
    assert_eq!(chat.echo_counts(), BTreeMap::from([("a".to_owned(), 1)]));
    assert_eq!(nested_count(&restarted.harness).await, 2);
    restarted.harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ends_the_call_when_a_resumed_script_ends_where_it_went_on_before() {
    let chat = codemode_chat(vec![], vec![]);
    let restarted = restart(
        &chat,
        r#"await tools.echo({ text: "a" }); if (load("k")) return "early"; await tools.hold({});"#,
        step(|harness, task| async move {
            edit_run(&harness, task, |run| {
                run.start.as_mut().unwrap().store = BTreeMap::from([("k".to_owned(), json!(true))]);
            })
            .await;
        }),
        // The live run acknowledged result 1 before the restart: it went on after it.
        step(|harness, task| async move {
            wait_until(|| {
                let harness = harness.clone();
                async move {
                    journal_of(&harness, task)
                        .await
                        .is_some_and(|j| j.entries.first().and_then(|e| e.issued_after) == Some(2))
                }
            })
            .await;
        }),
    )
    .await;
    assert!(restarted.result.is_error);
    assert!(
        restarted
            .result
            .text
            .contains("it ended after result 1, where it went on before"),
        "{}",
        restarted.result.text
    );
    restarted.harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ends_the_call_when_a_resumed_script_ends_before_calls_the_live_run_made_even_without_a_recorded_count(
) {
    let chat = codemode_chat(vec![], vec![]);
    let restarted = restart(
        &chat,
        r#"await tools.echo({ text: "a" }); if (load("k")) return "early"; await tools.echo({ text: "b" }); await tools.hold({});"#,
        step(|harness, task| async move {
            edit_run(&harness, task, |run| {
                run.start.as_mut().unwrap().store = BTreeMap::from([("k".to_owned(), json!(true))]);
            })
            .await;
            // As if the live run crashed before recording result 1's count.
            edit_journal(&harness, task, |journal| journal.entries[0].issued_after = None).await;
        }),
        noop(),
    )
    .await;
    assert!(restarted.result.is_error);
    assert!(
        restarted
            .result
            .text
            .contains("it ended after result 1, where it went on before"),
        "{}",
        restarted.result.text
    );
    restarted.harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ends_the_call_when_a_resumed_script_makes_a_call_an_earlier_attempt_admitted_with_other_arguments(
) {
    let chat = codemode_chat(vec![], vec![]);
    let restarted = restart(
        &chat,
        r#"await tools.echo({ text: load("k") ?? "a" }); await tools.hold({});"#,
        step(|harness, task| async move {
            edit_run(&harness, task, |run| {
                run.start.as_mut().unwrap().store =
                    BTreeMap::from([("k".to_owned(), json!("other"))]);
            })
            .await;
            // As if the restart came before the first journal commit: the rerun runs live from the start.
            edit_journal(&harness, task, |journal| journal.entries.clear()).await;
        }),
        noop(),
    )
    .await;
    assert!(restarted.result.is_error);
    assert!(
        restarted.result.text.contains("different path"),
        "{}",
        restarted.result.text
    );
    assert!(
        restarted.result.text.contains("call 1 is tools.echo"),
        "{}",
        restarted.result.text
    );
    assert_eq!(chat.echo_counts(), BTreeMap::from([("a".to_owned(), 1)]));
    restarted.harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn records_a_count_the_live_run_never_recorded_as_soon_as_a_replay_acknowledges_it() {
    let chat = codemode_chat(vec![], vec![]);
    let storage = storage();
    chat.setup.faux.respond([
        script(r#"await tools.echo({ text: "a" }); await tools.hold({});"#),
        done(),
    ]);
    let (harness, root) = open_with(storage.clone(), &chat.setup, None).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    chat.holds.reached.wait().await;
    harness.close(ctx()).await.unwrap();
    // As if result 1's count was never recorded; hold blocks again after the restart.
    chat.holds.reached.reset();
    storage.reopen();
    let (harness, _root) = open_with(storage.clone(), &chat.setup, None).await;
    let task = script_task(&harness).await;
    edit_journal(&harness, task, |journal| {
        journal.entries[0].issued_after = None
    })
    .await;
    harness.resume().unwrap();
    // The replay acknowledges result 1 and goes live; the script waits on hold, and the count is already recorded.
    chat.holds.reached.wait().await;
    wait_until(|| {
        let harness = harness.clone();
        async move {
            journal_of(&harness, task)
                .await
                .is_some_and(|j| j.entries.first().and_then(|e| e.issued_after) == Some(2))
        }
    })
    .await;
    harness.close(ctx()).await.unwrap();
    chat.holds.block.store(false, Ordering::SeqCst);
    storage.reopen();
    let (harness, _root) = open_with(storage.clone(), &chat.setup, None).await;
    harness.resume().unwrap();
    let settled = harness
        .submission(id, ctx())
        .await
        .unwrap()
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, pi_durable::types::SubmissionStatus::Done);
    harness.close(ctx()).await.unwrap();
}

fn failing_tool(name: &str) -> ToolRegistration {
    tool(name, false, |_, _, _| async {
        Ok(ToolExecutionResult {
            output: Some(vec![json!({"type": "text", "text": "permission denied"})]),
            is_error: Some(true),
            ..Default::default()
        })
    })
}

fn details_of(message: &Value) -> CodemodeToolDetails {
    serde_json::from_value(message["details"].clone()).expect("details")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lists_the_scripts_tool_calls_in_its_results_details() {
    let chat = codemode_chat(vec![], vec![]);
    add_tool(&chat.setup, failing_tool("fails"));
    let (harness, root) = run_once(
        &chat,
        vec![
            script(r#"await tools.echo({ text: "a" }); try { await tools.fails({}); } catch {} tools.hold({ id: 9 }); return 1;"#),
            done(),
        ],
    )
    .await;
    let details = details_of(&result_message(&all_entries(&root).await));
    // A call still running, or not yet launched, when the script ended shows as cancelled.
    let summary: Vec<(u64, &str, &str, &str)> = details
        .calls
        .iter()
        .map(|call| {
            (
                call.id,
                call.name.as_str(),
                call.args.as_str(),
                call.status.as_str(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (1, "echo", r#"{"text":"a"}"#, "ok"),
            (2, "fails", "{}", "error"),
            (3, "hold", r#"{"id":9}"#, "cancelled"),
        ]
    );
    assert_eq!(details.calls[1].error.as_deref(), Some("permission denied"));
    assert!(details.calls[0].duration_ms.is_some());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stores_no_outcome_when_the_host_closes_the_sandbox_and_replays_the_script_after_a_restart()
{
    let chat = codemode_chat(vec![], vec![]);
    let storage = storage();
    chat.setup.faux.respond([
        script(r#"await tools.echo({ text: "a" }); await tools.hold({}); return "done";"#),
        done(),
    ]);
    let (harness, root) = open_with(storage.clone(), &chat.setup, None).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    chat.holds.reached.wait().await;
    let task = script_task(&harness).await;
    // A host shutting down closes the sandbox before the Harness.
    chat.sandbox.close().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(run_of(&harness, task).await.unwrap().result.is_none());
    harness.close(ctx()).await.unwrap();
    // The next process has a new sandbox.
    chat.holds.block.store(false, Ordering::SeqCst);
    add_tool_extension(
        &chat.setup,
        create_codemode_tool(CodemodeToolOptions::new(new_sandbox())),
    );
    storage.reopen();
    let (harness, root) = open_with(storage.clone(), &chat.setup, None).await;
    harness.resume().unwrap();
    let settled = harness
        .submission(id, ctx())
        .await
        .unwrap()
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, pi_durable::types::SubmissionStatus::Done);
    let result = result_text(&root).await;
    assert_eq!((result.text.as_str(), result.is_error), ("done", false));
    assert_eq!(chat.echo_counts(), BTreeMap::from([("a".to_owned(), 1)]));
    harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn aborts_a_call_still_running_when_the_script_ends() {
    let chat = codemode_chat(vec![], vec![]);
    let (harness, root) = run_once(
        &chat,
        vec![
            script(r#"tools.hold({}); await tools.echo({ text: "a" }); return 1;"#),
            done(),
        ],
    )
    .await;
    let result = result_text(&root).await;
    assert_eq!((result.text.as_str(), result.is_error), ("1", false));
    let hold = nested_tasks(&harness)
        .await
        .into_iter()
        .find(|task| task.input["call"]["name"] == "hold")
        .unwrap();
    assert_eq!(chat.runs(), 1);
    assert!(
        matches!(
            &hold.state,
            TaskState::Terminal {
                outcome: TaskOutcome::Aborted { .. }
            }
        ),
        "{:?}",
        hold.state
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn admits_no_call_once_the_script_has_ended_even_one_it_made_before_ending() {
    let chat = codemode_chat(vec![], vec![]);
    chat.holds.block.store(false, Ordering::SeqCst);
    let storage = storage();
    // Hold the fingerprint commit, and so the admission of the script's call, until the script has ended.
    let held_storage = storage.clone();
    *chat.on_start.lock() = Some(Arc::new(move |run| {
        let held = held_storage.hold_commits();
        tokio::spawn(async move {
            run.result().await;
            held.release();
        });
    }));
    chat.setup
        .faux
        .respond([script(r#"tools.echo({ text: "late" }); return 1;"#), done()]);
    let (harness, root) = open_with(storage, &chat.setup, None).await;
    harness.resume().unwrap();
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let result = result_text(&root).await;
    assert_eq!((result.text.as_str(), result.is_error), ("1", false));
    assert!(chat.echo_counts().is_empty());
    assert_eq!(nested_count(&harness).await, 0);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checks_a_reruns_calls_against_an_earlier_attempts_before_admitting_any_later_call() {
    let chat = codemode_chat(vec![], vec![]);
    // With k set, call 1 has other arguments and call 2 is another tool than before; call 3 would be new.
    let restarted = restart(
        &chat,
        r#"const k = load("k");
        tools.echo({ text: k ?? "a" });
        if (k) tools.echo({ text: "new" });
        await tools.hold({});"#,
        step(|harness, task| async move {
            edit_run(&harness, task, |run| {
                run.start.as_mut().unwrap().store = BTreeMap::from([("k".to_owned(), json!("x"))]);
            })
            .await;
            // As if the restart came before the first journal commit.
            edit_journal(&harness, task, |journal| journal.entries.clear()).await;
        }),
        noop(),
    )
    .await;
    assert!(restarted.result.is_error);
    // The first run already made more calls than before.
    assert!(
        restarted
            .result
            .text
            .contains("its first run made 3 calls, where it had made 2"),
        "{}",
        restarted.result.text
    );
    assert_eq!(nested_count(&restarted.harness).await, 2);
    assert_eq!(chat.echo_counts(), BTreeMap::from([("a".to_owned(), 1)]));
    restarted.harness.close(ctx()).await.unwrap();
}

fn pick_global() -> CodemodeGlobal {
    CodemodeGlobal::new("pick", |_, _, _| async { Ok(Some(json!(1))) })
}

fn set_store_k(value: Value) -> RestartStep {
    step(move |harness, task| async move {
        edit_run(&harness, task, move |run| {
            run.start.as_mut().unwrap().store = BTreeMap::from([("k".to_owned(), value)]);
        })
        .await;
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ends_the_call_when_a_rerun_makes_a_global_call_where_an_earlier_attempt_made_a_tool_call()
{
    let chat = codemode_chat(vec![pick_global()], vec![]);
    let restarted = restart(
        &chat,
        r#"if (load("k")) { await pick(); await tools.echo({ text: "new" }); } else { await tools.hold({}); }"#,
        set_store_k(json!(true)),
        noop(),
    )
    .await;
    assert!(restarted.result.is_error);
    assert!(
        restarted
            .result
            .text
            .contains("call 1 is pick(), but was tools.hold({})"),
        "{}",
        restarted.result.text
    );
    assert!(chat.echo_counts().is_empty());
    restarted.harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ends_the_call_when_a_reruns_first_run_makes_fewer_calls_than_an_earlier_attempt_admitted()
{
    // Live, the first run admits hold 1 and hold 2. With k set, it makes only hold 1, and after its result a global and a
    // new tool call: the global's ID is hold 2's key, which no check after the release would see.
    let chat = codemode_chat(vec![pick_global()], vec![]);
    let restarted = restart(
        &chat,
        r#"const k = load("k");
        const first = tools.hold({ id: 1 });
        if (!k) tools.hold({ id: 2 });
        await first;
        await pick();
        await tools.echo({ text: "new" });"#,
        set_store_k(json!(true)),
        step(|harness, task| async move {
            wait_until(|| {
                let harness = harness.clone();
                async move {
                    journal_of(&harness, task)
                        .await
                        .is_some_and(|j| j.first_issued == Some(2))
                }
            })
            .await;
        }),
    )
    .await;
    assert!(restarted.result.is_error);
    assert!(
        restarted
            .result
            .text
            .contains("its first run made 1 calls, where it had made 2"),
        "{}",
        restarted.result.text
    );
    assert!(chat.echo_counts().is_empty());
    restarted.harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ends_the_call_when_a_rerun_without_journal_entries_ends_in_its_first_run_where_it_went_on_before(
) {
    let chat = codemode_chat(vec![], vec![]);
    let restarted = restart(
        &chat,
        r#"if (load("k")) { store("x", 1); return "early"; } await tools.hold({});"#,
        set_store_k(json!(true)),
        step(|harness, task| async move {
            wait_until(|| {
                let harness = harness.clone();
                async move {
                    journal_of(&harness, task)
                        .await
                        .is_some_and(|j| j.first_issued == Some(1))
                }
            })
            .await;
        }),
    )
    .await;
    assert!(restarted.result.is_error);
    assert!(
        restarted
            .result
            .text
            .contains("it ended after result 0, where it went on before"),
        "{}",
        restarted.result.text
    );
    restarted.harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checks_every_call_a_rerun_holds_before_launching_any_of_them() {
    // Live, call 1 is a global that never finishes and call 2 is hold; with k set, call 1 is a new tool call and call 2
    // holds with other arguments. Checking call 1 alone would launch it before call 2's conflict shows.
    let forever = CodemodeGlobal::new("forever", |_, _, context| async move {
        if let Some(signal) = context.abort_signal() {
            signal.wait().await;
        }
        Ok(Some(Value::Null))
    });
    let chat = codemode_chat(vec![forever], vec![]);
    let restarted = restart(
        &chat,
        r#"const k = load("k");
        if (k) tools.echo({ text: "new" }); else forever();
        await tools.hold({ id: k ? 2 : 1 });"#,
        set_store_k(json!(true)),
        noop(),
    )
    .await;
    assert!(restarted.result.is_error);
    assert!(
        restarted
            .result
            .text
            .contains(r#"call 2 is tools.hold({"id":2}), but was tools.hold({"id":1})"#),
        "{}",
        restarted.result.text
    );
    assert!(chat.echo_counts().is_empty());
    assert_eq!(nested_count(&restarted.harness).await, 1);
    restarted.harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keeps_a_globals_undefined_result_undefined_live_and_replayed() {
    let chat = codemode_chat(
        vec![CodemodeGlobal::new("nothing", |_, _, _| async { Ok(None) })],
        vec![],
    );
    let restarted = restart(
        &chat,
        "const before = await nothing(); await tools.hold({}); return [before === undefined, (await nothing()) === undefined];",
        noop(),
        noop(),
    )
    .await;
    assert_eq!(restarted.result.text, "[true,true]");
    assert!(!restarted.result.is_error);
    restarted.harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rejects_a_failed_tool_call_with_its_error_text_and_structured_output() {
    let chat = codemode_chat(vec![], vec![]);
    add_tool(&chat.setup, failing_tool("fails"));
    chat.holds.block.store(false, Ordering::SeqCst);
    let (harness, root) = run_once(
        &chat,
        vec![script("try { await tools.fails({}); } catch (e) { return [e.message, e.structuredOutput]; }"), done()],
    )
    .await;
    let result = result_text(&root).await;
    assert_eq!(
        (result.text.as_str(), result.is_error),
        (r#"["permission denied","permission denied"]"#, false)
    );
    harness.close(ctx()).await.unwrap();
}

fn exit_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"output": {"type": "string"}, "exitCode": {"type": "number"}},
        "required": ["output", "exitCode"]
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resolves_a_schema_tools_error_result_that_carries_its_value_and_rejects_one_without_with_its_text(
) {
    let chat = codemode_chat(vec![], vec![]);
    let empty = json!({"type": "object", "properties": {}});
    // Like bash on a nonzero exit: an error result with its value.
    let mut run = ToolRegistration::new("run", "run", empty.clone(), |_, _, _| async {
        Ok(ToolExecutionResult {
            output: Some(vec![json!({"type": "text", "text": "no matches"})]),
            structured_output: Some(json!({"output": "no matches", "exitCode": 1})),
            is_error: Some(true),
            ..Default::default()
        })
    });
    run.structured_output_schema = Some(exit_schema());
    add_tool(&chat.setup, run);
    let mut denied = ToolRegistration::new("denied", "denied", empty, |_, _, _| async {
        Ok(ToolExecutionResult {
            output: Some(vec![json!({"type": "text", "text": "permission denied"})]),
            is_error: Some(true),
            ..Default::default()
        })
    });
    denied.structured_output_schema = Some(exit_schema());
    add_tool(&chat.setup, denied);
    chat.holds.block.store(false, Ordering::SeqCst);
    let (harness, root) = run_once(
        &chat,
        vec![
            script(
                r#"const r = await tools.run({});
                let e; try { await tools.denied({}); } catch (error) { e = [error.message, error.structuredOutput ?? null]; }
                return [r.exitCode, r.output, e];"#,
            ),
            done(),
        ],
    )
    .await;
    let result = result_text(&root).await;
    assert_eq!(
        (result.text.as_str(), result.is_error),
        (r#"[1,"no matches",["permission denied",null]]"#, false)
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resolves_a_schema_less_tool_with_its_text_as_its_declaration_says_also_when_it_returned_images(
) {
    let chat = codemode_chat(vec![], vec![]);
    let picture = ToolRegistration::new(
        "picture",
        "picture",
        json!({"type": "object", "properties": {"caption": {"type": "boolean"}}, "required": ["caption"]}),
        |args, _, _| async move {
            let mut output = Vec::new();
            if args.get("caption") == Some(&json!(true)) {
                output.push(json!({"type": "text", "text": "a cat"}));
            }
            output.push(json!({"type": "image", "data": PNG, "mimeType": "image/png"}));
            Ok(ToolExecutionResult {
                output: Some(output),
                ..Default::default()
            })
        },
    );
    add_tool(&chat.setup, picture);
    chat.holds.block.store(false, Ordering::SeqCst);
    let (harness, root) = run_once(
        &chat,
        vec![script("return [await tools.picture({ caption: true }), await tools.picture({ caption: false })];"), done()],
    )
    .await;
    let result = result_text(&root).await;
    assert_eq!(
        (result.text.as_str(), result.is_error),
        (r#"["a cat",""]"#, false)
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delivers_a_result_only_after_its_journal_commit() {
    let storage = storage();
    let seen: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let (first_seen, first_storage, second_seen) = (seen.clone(), storage.clone(), seen.clone());
    let globals = vec![
        CodemodeGlobal::new("first", move |_, _, _| {
            let (seen, storage) = (first_seen.clone(), first_storage.clone());
            async move {
                seen.lock().push("first");
                // The next commit is this result's journal commit: it never lands.
                storage.fail_next_commit(Error::msg("lost"));
                Ok(Some(json!(1)))
            }
        }),
        CodemodeGlobal::new("second", move |_, _, _| {
            let seen = second_seen.clone();
            async move {
                seen.lock().push("second");
                Ok(Some(json!(2)))
            }
        }),
    ];
    let chat = codemode_chat(globals, vec![]);
    chat.holds.block.store(false, Ordering::SeqCst);
    chat.setup
        .faux
        .respond([script("await first(); await second();"), done()]);
    let (harness, root) = open_with(storage, &chat.setup, None).await;
    harness.resume().unwrap();
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    wait_until(|| {
        let seen = seen.clone();
        async move { seen.lock().contains(&"first") }
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(*seen.lock(), vec!["first"]);
    let _ = harness.close(ctx()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refuses_to_resume_when_the_sandboxs_fingerprint_or_the_code_mode_version_changed() {
    for field in ["fingerprint", "version"] {
        let chat = codemode_chat(vec![], vec![]);
        let restarted = restart(
            &chat,
            r#"await tools.hold({}); await tools.echo({ text: "late" });"#,
            step(move |harness, task| async move {
                edit_run(&harness, task, move |run| {
                    let start = run.start.as_mut().unwrap();
                    if field == "fingerprint" {
                        start.fingerprint = Some("another sandbox".into());
                    } else {
                        start.version = 0;
                    }
                })
                .await;
            }),
            noop(),
        )
        .await;
        assert!(restarted.result.is_error, "{field}");
        assert!(
            restarted.result.text.contains("cannot resume"),
            "{field}: {}",
            restarted.result.text
        );
        assert!(chat.echo_counts().is_empty());
        restarted.harness.close(ctx()).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn times_a_script_out_across_a_restart_without_admitting_new_calls() {
    let chat = codemode_chat(vec![], vec![]);
    let restarted = restart(
        &chat,
        "// @options: {\"timeout_ms\": 300}\nawait tools.hold({}); await tools.echo({ text: \"late\" });",
        step(|_, _| async { tokio::time::sleep(Duration::from_millis(400)).await }),
        noop(),
    )
    .await;
    assert!(restarted.result.is_error);
    assert!(
        restarted.result.text.contains("deadline passed"),
        "{}",
        restarted.result.text
    );
    assert!(chat.echo_counts().is_empty());
    assert_eq!(chat.starts(), 1);
    restarted.harness.close(ctx()).await.unwrap();
}

struct StopAfterCodemode {
    block: Arc<std::sync::atomic::AtomicBool>,
    reached: Signal,
}

#[async_trait]
impl ToolHooks for StopAfterCodemode {
    async fn after_tool(
        &self,
        call: &ToolHookCall,
        _result: &ToolExecutionResult,
        _api: &HookApi,
        context: &Context,
    ) -> Result<Option<ToolExecutionResult>> {
        if call.name != "codemode" || !self.block.load(Ordering::SeqCst) {
            return Ok(None);
        }
        self.reached.set();
        if let Some(signal) = context.abort_signal() {
            signal.wait().await;
        }
        Ok(None)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn returns_a_decided_outcome_after_a_restart_without_running_the_script_again() {
    let chat = codemode_chat(vec![], vec![]);
    let storage = storage();
    chat.holds.block.store(false, Ordering::SeqCst);
    chat.setup
        .faux
        .respond([script(r#"return "first""#), done()]);
    // Stop after execute() returned, so after the outcome is stored, and before the result commits.
    let block = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let reached = Signal::new();
    chat.setup
        .registry
        .install(
            Extension::new("stop").with_hook(tool_hook(StopAfterCodemode {
                block: block.clone(),
                reached: reached.clone(),
            })),
        )
        .unwrap();
    let (harness, root) = open_with(storage.clone(), &chat.setup, None).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    reached.wait().await;
    let task = script_task(&harness).await;
    assert!(run_of(&harness, task).await.unwrap().result.is_some());
    harness.close(ctx()).await.unwrap();
    block.store(false, Ordering::SeqCst);
    storage.reopen();
    let (harness, root) = open_with(storage.clone(), &chat.setup, None).await;
    harness.resume().unwrap();
    let settled = harness
        .submission(id, ctx())
        .await
        .unwrap()
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, pi_durable::types::SubmissionStatus::Done);
    let result = result_text(&root).await;
    assert_eq!((result.text.as_str(), result.is_error), ("first", false));
    assert_eq!(chat.starts(), 1);
    harness.close(ctx()).await.unwrap();
}

fn second_block_text(entry: &pi_durable::types::EntryRecord) -> String {
    entry.model.as_ref().unwrap()[0]["content"][1]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keeps_store_values_per_conversation_as_of_a_forks_entry() {
    let chat = codemode_chat(vec![], vec![]);
    chat.holds.block.store(false, Ordering::SeqCst);
    chat.setup.faux.respond([
        script(r#"store("k", 1); return load("k")"#),
        done(),
        script(r#"return [load("k") ?? null]"#),
        done(),
    ]);
    let (harness, root) = open_with(storage(), &chat.setup, None).await;
    harness.resume().unwrap();
    root.submit(SubmissionDraft::input("first"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let first_user = all_entries(&root)
        .await
        .into_iter()
        .find(|entry| entry.kind == "pi.user")
        .unwrap();
    root.submit(SubmissionDraft::input("second"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let results: Vec<_> = all_entries(&root)
        .await
        .into_iter()
        .filter(|entry| entry.kind == "pi.tool-result")
        .collect();
    let texts: Vec<String> = results.iter().map(second_block_text).collect();
    assert_eq!(texts, vec!["1".to_owned(), "[1]".to_owned()]);
    // A fork at the first input is from before the first script stored anything.
    chat.setup
        .faux
        .respond([script(r#"return [load("k") ?? null]"#), done()]);
    let fork = root
        .fork(
            first_user.id,
            pi_durable::harness::ConversationCreateOptions::new(
                pi_durable::types::ConversationOwnership::Ownerless,
            ),
            ctx(),
        )
        .await
        .unwrap();
    fork.submit(SubmissionDraft::input("fork"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let fork_entries = all_entries(&fork).await;
    let fork_result = fork_entries
        .iter()
        .rfind(|entry| entry.kind == "pi.tool-result")
        .unwrap();
    assert_eq!(second_block_text(fork_result), "[null]");
    harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn journals_results_that_finish_together_in_one_commit() {
    let release = Signal::new();
    let waiting = Arc::new(AtomicUsize::new(0));
    let (wait_release, wait_count) = (release.clone(), waiting.clone());
    let chat = codemode_chat(
        vec![CodemodeGlobal::new("wait", move |_, _, _| {
            let (release, waiting) = (wait_release.clone(), wait_count.clone());
            async move {
                if waiting.fetch_add(1, Ordering::SeqCst) + 1 == 50 {
                    release.set();
                }
                release.wait().await;
                Ok(Some(Value::Null))
            }
        })],
        vec![],
    );
    chat.holds.block.store(false, Ordering::SeqCst);
    chat.setup.faux.respond([
        script("return (await Promise.all(Array.from({ length: 50 }, () => wait()))).length"),
        done(),
    ]);
    let (harness, root) = open_with(storage(), &chat.setup, None).await;
    harness.resume().unwrap();
    let journal_commits = Arc::new(AtomicUsize::new(0));
    let counter = journal_commits.clone();
    let _unsubscribe = harness
        .session()
        .subscribe_commits(move |publication, _| {
            for change in &publication.changes {
                if let CommitChange::Document(DocumentCommitChange::Document { record, .. }) =
                    change
                {
                    if record.kind == "pi.codemode.journal" {
                        counter.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
        })
        .unwrap();
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let result = result_text(&root).await;
    assert_eq!((result.text.as_str(), result.is_error), ("50", false));
    // The journal's creation and a few groups, not one commit per result (51).
    // Batching depends on the machine's scheduling: the Ubuntu CI runner
    // observed 10 commits for 50 concurrently finishing results, while a
    // no-batch implementation would commit 51 times.
    assert!(
        journal_commits.load(Ordering::SeqCst) <= 20,
        "{}",
        journal_commits.load(Ordering::SeqCst)
    );
    harness.close(ctx()).await.unwrap();
}

// ---- output and tool search ----

struct Scripted {
    text: String,
    message: Value,
    /// Keeps the environment's directory alive.
    dir: tempfile::TempDir,
}

/// Run `code` once in a chat with a local environment; the result's content and details.
async fn run_script(code: &str, chat: Option<Chat>) -> Scripted {
    let chat = chat.unwrap_or_else(|| codemode_chat(vec![], vec![]));
    chat.holds.block.store(false, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let env: Arc<dyn pi_durable::env::ExecutionEnv> = Arc::new(HookedEnv::new(dir.path()));
    chat.setup.faux.respond([script(code), done()]);
    let (harness, root) = open_with(storage(), &chat.setup, Some(env)).await;
    harness.resume().unwrap();
    root.submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let message = result_message(&all_entries(&root).await);
    harness.close(ctx()).await.unwrap();
    let text: String = message["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| match item["text"].as_str() {
            Some(text) => text.to_owned(),
            None => format!("<{}>", item["type"].as_str().unwrap_or("")),
        })
        .collect();
    Scripted { text, message, dir }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lays_out_text_items_console_lines_and_the_returned_value_under_a_header() {
    let scripted = run_script(
        r#"text("one"); console.log("log", 1); text({ two: 2 }); return "three";"#,
        None,
    )
    .await;
    let text = scripted.text;
    assert!(text.starts_with("Script completed\nWall time "), "{text}");
    assert!(text.contains(" seconds\nOutput:\n"));
    assert!(
        text.contains(
            "==> text 1/3 <==\none\n==> text 2/3 <==\n{\"two\":2}\n==> text 3/3 <==\nthree"
        ),
        "{text}"
    );
    assert!(
        text.contains("<console_output>\nlog 1\n</console_output>"),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cuts_text_past_the_token_budget_to_its_start_and_end_with_the_full_text_in_a_file() {
    let scripted = run_script(
        "// @options: {\"max_output_tokens\": 20}\ntext(\"BEGIN\" + \"x\".repeat(1000) + \"END\");",
        None,
    )
    .await;
    assert!(scripted.text.contains("Warning: truncated output"));
    assert!(scripted.text.contains("BEGIN"));
    assert!(scripted.text.contains("END"));
    let path = details_of(&scripted.message)
        .full_output_path
        .expect("a full output path");
    assert!(scripted.text.contains(&format!("[Full output: {path}")));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("BEGIN{}END", "x".repeat(1000))
    );
    drop(scripted.dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keeps_a_result_inside_the_tools_output_limits_whatever_max_output_tokens_says_spilling_the_rest(
) {
    // 6 MiB of text: over the Harness's 4 MiB limit, which would cut it without a spill file.
    let big = run_script(
        "// @options: {\"max_output_tokens\": 2000000}\nreturn \"x\".repeat(6 * 1024 * 1024);",
        None,
    )
    .await;
    assert!(big.text.contains("Warning: truncated output"));
    assert!(big.text.len() <= 1024 * 1024 + 1000, "{}", big.text.len());
    let path = details_of(&big.message).full_output_path.unwrap();
    assert_eq!(std::fs::metadata(path).unwrap().len(), 6 * 1024 * 1024);
    // 200,000 short lines: within the byte limit, over the 100,000 lines one.
    let long = run_script(
        "// @options: {\"max_output_tokens\": 2000000}\nreturn Array.from({ length: 200000 }, () => \"a\").join(\"\\n\");",
        None,
    )
    .await;
    assert!(long.text.contains("Warning: truncated output"));
    assert!(long.text.split('\n').count() < 100_000);
    assert!(details_of(&long.message).full_output_path.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_the_results_files_to_the_same_paths_when_it_reruns_after_a_crash() {
    let chat = codemode_chat(vec![], vec![]);
    chat.holds.block.store(false, Ordering::SeqCst);
    let dir = tempfile::tempdir().unwrap();
    let written = Signal::new();
    let path: Arc<Mutex<Option<String>>> = Arc::default();
    // The process dies after the full output was written and before the result was committed.
    let mut crashing = HookedEnv::new(dir.path());
    let (hook_written, hook_path) = (written.clone(), path.clone());
    crashing.after_write = Some(Arc::new(move |written_path, context| {
        let (written, path) = (hook_written.clone(), hook_path.clone());
        Box::pin(async move {
            *path.lock() = Some(written_path);
            written.set();
            if let Some(signal) = context.abort_signal() {
                signal.wait().await;
            }
        })
    }));
    let storage = storage();
    chat.setup.faux.respond([
        script("// @options: {\"max_output_tokens\": 20}\nreturn \"x\".repeat(1000);"),
        done(),
    ]);
    let env: Arc<dyn pi_durable::env::ExecutionEnv> = Arc::new(crashing);
    let (harness, root) = open_with(storage.clone(), &chat.setup, Some(env)).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    written.wait().await;
    let first = path.lock().clone().unwrap();
    harness.close(ctx()).await.unwrap();
    storage.reopen();
    let env: Arc<dyn pi_durable::env::ExecutionEnv> = Arc::new(HookedEnv::new(dir.path()));
    let (harness, root) = open_with(storage.clone(), &chat.setup, Some(env)).await;
    harness.resume().unwrap();
    let settled = harness
        .submission(id, ctx())
        .await
        .unwrap()
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, pi_durable::types::SubmissionStatus::Done);
    let details = details_of(&result_message(&all_entries(&root).await));
    assert_eq!(details.full_output_path.as_deref(), Some(first.as_str()));
    let parent = std::path::Path::new(&first).parent().unwrap();
    let names: Vec<String> = std::fs::read_dir(parent)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["output.txt".to_owned()]);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn saves_images_to_files_and_names_them_next_to_the_image() {
    let scripted = run_script(&format!(r#"image("data:image/png;base64,{PNG}");"#), None).await;
    let start = scripted
        .text
        .find("[Image saved to ")
        .expect("a saved image label")
        + "[Image saved to ".len();
    let rest = &scripted.text[start..];
    let path = &rest[..rest.find(' ').unwrap()];
    assert!(
        rest[path.len()..].starts_with(" (image/png, "),
        "{}",
        scripted.text
    );
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(base64::engine::general_purpose::STANDARD.encode(bytes), PNG);
    assert!(scripted.message["content"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["type"] == "image"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_a_deferred_tool_the_model_is_not_offered_and_finds_it_in_all_tools() {
    let chat = codemode_chat(vec![], vec![]);
    let mut later = ToolRegistration::new(
        "later",
        "A deferred tool",
        json!({"type": "object", "properties": {}}),
        |_, _, _| async { Ok(ToolExecutionResult::text("later ran")) },
    );
    later.deferred = true;
    add_tool(&chat.setup, later);
    let scripted = run_script(
        r#"return [await tools.later({}), ALL_TOOLS.some((tool) => tool.name === "later")];"#,
        Some(chat),
    )
    .await;
    assert!(
        scripted.text.contains(r#"["later ran",true]"#),
        "{}",
        scripted.text
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reports_a_failed_script_with_its_error_and_the_calls_already_made() {
    let scripted = run_script(
        r#"await tools.echo({ text: "a" }); throw new Error("boom");"#,
        None,
    )
    .await;
    assert_eq!(scripted.message["isError"], true);
    assert!(
        scripted.text.starts_with("Script failed\n"),
        "{}",
        scripted.text
    );
    assert!(scripted.text.contains("Error: boom"));
    assert!(
        scripted
            .text
            .contains("Tool calls made before the failure (they are not undone): echo (ok)"),
        "{}",
        scripted.text
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finds_tools_with_search_tools_describe_tool_and_describe_namespace_and_lists_them_in_all_tools(
) {
    let chat = codemode_chat(
        vec![],
        vec![
            CodemodeNamespace::new("github", "mcp__github__").with_description("GitHub MCP server")
        ],
    );
    add_tool(
        &chat.setup,
        tool("mcp__github__list_issues", false, |_, _, _| async {
            Ok(ToolExecutionResult {
                output: Some(Vec::new()),
                ..Default::default()
            })
        }),
    );
    let scripted = run_script(
        r#"const found = await searchTools("issues");
        const inNamespace = await searchTools("echo", { namespace: "github" });
        return {
            found: found.map((tool) => tool.name),
            inNamespace,
            described: (await describeTool("echo")).includes("echo(args:"),
            missing: (await describeTool("nope")) ?? null,
            namespace: await describeNamespace("github"),
            all: ALL_TOOLS.map((tool) => tool.name).includes("mcp__github__list_issues"),
        };"#,
        Some(chat),
    )
    .await;
    let body = codemode_support::strip_header(&scripted.text);
    let parsed: Value =
        serde_json::from_str(&body).unwrap_or_else(|error| panic!("{error}: {body}"));
    assert_eq!(
        parsed,
        json!({
            "found": ["mcp__github__list_issues"],
            "inNamespace": [],
            "described": true,
            "missing": null,
            "namespace": {"name": "github", "description": "GitHub MCP server", "tools": ["mcp__github__list_issues"]},
            "all": true,
        })
    );
}
