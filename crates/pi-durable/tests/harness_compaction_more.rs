//! Port of `test/harness-compaction.test.ts`, part 3: events and live status, edge cases, blocking and manual
//! compaction together, pinning and late policy changes, recovery, the inbox, a blocked compaction and context
//! contributions. See `harness_compaction` for the cases dropped across all parts; recovery reopens
//! `MemoryStorage` (`MemoryStorage::reopen`) where TypeScript reopens SQLite.
//!
//! Part-specific deviations:
//! - "treats silent overflow as an ordinary answer": the TS case puts the thresholds out of reach with
//!   `reserveTokens: -100000`; Rust policy fields are unsigned, so the policy keeps `keepRecentTokens: 100_000`
//!   (no cut exists) instead.
//! - "blocked compaction": the newer-version stored task is a hand-built `Task` named `pi.compaction` at version 2.

mod harness_compaction_support;
mod harness_more_support;
mod harness_support;
mod support;

use std::sync::Arc;

use harness_compaction_support::*;
use harness_more_support::{aborted, Latch};
use harness_support::*;
use parking_lot::Mutex;
use pi_durable::harness::live::update_live;
use pi_durable::harness::{
    define_task, CompactionDecision, NextTaskState, SubmissionDraft, TaskInspectionState,
};
use pi_durable::types::{
    ContextEdit, ContextEditAction, EntryDraft, SessionEnd, Storage, SubmissionStatus, TaskOptions,
    TaskOutcome, TaskOwnership, TaskStatus,
};
use serde_json::{json, Value};
use support::ControlledStorage;

fn background() -> pi_durable::harness::PartialCompactionPolicy {
    policy(true, 500, 150, 1000)
}

fn blocking() -> pi_durable::harness::PartialCompactionPolicy {
    policy(true, 300, 150, 0)
}

fn has_compaction(kinds: &[String]) -> bool {
    kinds.iter().any(|kind| kind == "pi.compaction")
}

fn user(content: &str) -> Value {
    json!({"role": "user", "content": content, "timestamp": 0})
}

// ─── Events and live status ───────────────────────────────────────────────

#[tokio::test]
async fn reports_start_and_end_and_the_retry_backoff_in_a_late_joiners_snapshot() {
    let chat = fresh().await;
    chat.history().await;
    chat.set_retry(2, 60_000);
    let events = Events::watch(&chat.root).await;
    chat.faux.summary_msg(failure("overloaded"));
    let id = chat.compact().await;
    let probe = chat.root.clone();
    let harness = chat.harness.clone();
    wait_for(|| {
        let (harness, probe) = (harness.clone(), probe.clone());
        async move {
            let live = harness
                .session()
                .snapshot_as::<pi_durable::harness::live::LiveState>(
                    pi_durable::harness::live::live_doc(),
                    probe.id,
                    ctx(),
                )
                .await
                .unwrap()
                .unwrap_or_default();
            live.compactions
                .and_then(|list| list.first().cloned())
                .is_some_and(|status| status.retry.is_some())
        }
    })
    .await;
    let late = chat.root.watch_events(ctx()).await.unwrap();
    let compactions = late.snapshot["compactions"].clone();
    assert_eq!(compactions[0]["retry"]["error"], "overloaded");
    assert!(compactions[0]["retry"]["at"].is_u64());
    let mut without_retry = compactions[0].clone();
    without_retry.as_object_mut().unwrap().remove("retry");
    assert_eq!(compactions.as_array().unwrap().len(), 1);
    assert_eq!(
        without_retry,
        json!({"taskId": id, "reason": "manual", "blocking": false, "attempt": 1})
    );
    late.stop().await;
    chat.harness.abort_task(id, ctx()).await.unwrap();
    events.wait_for("compaction_end").await;
    let compaction_events: Vec<Value> = events
        .all()
        .into_iter()
        .filter(|event| {
            event["type"]
                .as_str()
                .is_some_and(|kind| kind.starts_with("compaction_"))
        })
        .collect();
    assert_eq!(
        compaction_events,
        [
            json!({"type": "compaction_start", "taskId": id, "reason": "manual", "blocking": false}),
            json!({"type": "compaction_end", "taskId": id, "reason": "manual"})
        ]
    );
    events.stream.stop().await;
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn lists_concurrent_compactions_in_task_id_order() {
    let chat = fresh().await;
    chat.history().await;
    let (first, second) = (Latch::new(), Latch::new());
    chat.faux
        .summary(gated(&Latch::new(), answer("SUMMARY"), Some(&first)));
    chat.faux
        .summary(gated(&Latch::new(), answer("SUMMARY"), Some(&second)));
    let a = chat.compact().await;
    let b = chat.compact().await;
    first.wait().await;
    second.wait().await;
    assert_eq!(
        chat.live()
            .await
            .compactions
            .unwrap()
            .iter()
            .map(|status| status.task_id)
            .collect::<Vec<_>>(),
        [a, b]
    );
    chat.root.abort(ctx(), Default::default()).await.unwrap();
    assert!(chat.live().await.compactions.is_none());
    chat.harness.close(ctx()).await.unwrap();
}

// ─── Edge cases ───────────────────────────────────────────────────────────

#[tokio::test]
async fn keeps_the_one_compaction_limit_through_a_retry_backoff() {
    let chat = fresh_window(1000).await;
    chat.history().await;
    chat.compaction(blocking());
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let asked = asked.clone();
        add_compaction_hook(
            &chat.registry,
            compaction_hook(move |_, _| {
                asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { Ok(Some(CompactionDecision::Decline)) }
            }),
        );
    }
    chat.faux.agent_msg(failure("overloaded"));
    chat.turn(&text("u4", 200), "a4").await;
    // One blocking compaction, declined; the retried preparation, still above the threshold, started no other.
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(chat.faux.agent_requests().len(), 5);
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn does_not_start_a_background_compaction_when_a_manual_one_was_admitted_during_preparation()
{
    let chat = fresh_window(2000).await;
    chat.history().await;
    chat.compaction(background());
    let (rendering, release) = (Latch::new(), Latch::new());
    let hold = Arc::new(std::sync::atomic::AtomicBool::new(true));
    {
        let (rendering, release, hold) = (rendering.clone(), release.clone(), hold.clone());
        add_section(&chat.registry, "slow", true, move || {
            let (rendering, release, hold) = (rendering.clone(), release.clone(), hold.clone());
            async move {
                if hold.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    rendering.set();
                    release.wait().await;
                }
                "slow".to_owned()
            }
        });
    }
    let reached = Latch::new();
    chat.faux
        .summary(gated(&Latch::new(), answer("SUMMARY"), Some(&reached)));
    chat.faux.agent_msg(answer("a4"));
    let input = chat
        .root
        .submit(SubmissionDraft::input(text("u4", 100)), ctx())
        .await
        .unwrap();
    rendering.wait().await;
    let manual = chat.compact().await;
    reached.wait().await;
    release.set();
    assert_eq!(
        input.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    assert_eq!(
        chat.compaction_tasks()
            .await
            .iter()
            .map(|task| task.id)
            .collect::<Vec<_>>(),
        [manual]
    );
    // A background compaction would have sent its own summarization request.
    assert_eq!(chat.faux.summary_requests().len(), 1);
    chat.harness.abort_task(manual, ctx()).await.unwrap();
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn starts_no_background_compaction_after_a_blocking_one_in_the_same_generation() {
    let chat = fresh_window(2000).await;
    chat.history().await;
    // Blocking at 1500, background at 200: the kept part stays above the background threshold.
    chat.compaction(policy(true, 500, 400, 1300));
    chat.faux.summary_msg(answer("SUMMARY"));
    chat.turn(&text("u4", 1000), "a4").await;
    assert_eq!(chat.faux.summary_requests().len(), 1);
    assert!(chat.compaction_tasks().await.is_empty());
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_the_run_when_its_blocking_compaction_faults_and_records_the_fault() {
    let chat = fresh_window(1000).await;
    chat.history().await;
    chat.compaction(blocking());
    chat.faux.fail_next_summary_stream("no credentials");
    let input = chat
        .root
        .submit(SubmissionDraft::input(text("u4", 200)), ctx())
        .await
        .unwrap();
    let settled = input.wait(ctx()).await.unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("model_error"))
    );
    assert_eq!(
        settled.detail,
        Some(json!("Compaction failed: no credentials"))
    );
    assert!(!has_compaction(&chat.kinds().await));
    let state = chat.live().await;
    assert!(state.compactions.is_none());
    let failure = state.compaction_failure.unwrap();
    assert_eq!(
        (
            serde_json::to_value(failure.reason).unwrap(),
            failure.error.as_str()
        ),
        (json!("threshold"), "no credentials")
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_an_overflow_run_with_its_text_when_its_compaction_is_aborted_directly_or_itself_overflows(
) {
    for how in ["abort", "overflow"] {
        let chat = fresh().await;
        chat.history().await;
        chat.compaction(policy(true, 1000, 150, 0));
        let reached = Latch::new();
        if how == "abort" {
            chat.faux
                .summary(gated(&Latch::new(), answer("SUMMARY"), Some(&reached)));
        } else {
            chat.faux
                .summary_msg(failure("prompt is too long for the summary"));
        }
        chat.faux.agent_msg(failure(OVERFLOW));
        let input = chat
            .root
            .submit(SubmissionDraft::input(text("u4", 100)), ctx())
            .await
            .unwrap();
        if how == "abort" {
            reached.wait().await;
            let child = chat.compaction_tasks().await.remove(0);
            chat.harness.abort_task(child.id, ctx()).await.unwrap();
        }
        let settled = input.wait(ctx()).await.unwrap();
        assert_eq!(
            (settled.status, settled.reason.as_deref(), settled.detail),
            (
                SubmissionStatus::Unanswered,
                Some("model_error"),
                Some(json!(OVERFLOW))
            ),
            "{how}"
        );
        assert!(chat.live().await.compactions.is_none(), "{how}");
        chat.harness.close(ctx()).await.unwrap();
    }
}

#[tokio::test]
async fn treats_a_length_stop_as_an_ordinary_answer_not_an_overflow() {
    let chat = fresh().await;
    chat.history().await;
    chat.compaction(policy(true, 1000, 150, 0));
    let mut message = assistant_with("cut short", &[], "length");
    message["errorMessage"] = json!(OVERFLOW);
    chat.faux.agent_msg(message);
    let input = chat
        .root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap();
    assert_eq!(
        input.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    assert_eq!(chat.faux.summary_requests().len(), 0);
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn orders_the_events_of_a_summary_placed_at_once() {
    let chat = fresh().await;
    chat.history().await;
    let events = Events::watch(&chat.root).await;
    chat.faux.summary_msg(answer("SUMMARY"));
    let id = chat.compact().await;
    chat.outcome(id).await;
    events.wait_for("compaction_end").await;
    let types = events.types();
    let end = types
        .iter()
        .position(|kind| kind == "compaction_end")
        .unwrap();
    let batch: Vec<&str> = types[end - 2..(end + 3).min(types.len())]
        .iter()
        .map(String::as_str)
        .collect();
    assert_eq!(
        batch,
        [
            "message_start",
            "message_end",
            "compaction_end",
            "submission",
            "usage_changed"
        ]
    );
    events.stream.stop().await;
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn puts_compaction_start_last_in_the_batch_of_the_preparation_commit() {
    let chat = fresh_window(2000).await;
    chat.history().await;
    chat.compaction(background());
    let events = Events::watch(&chat.root).await;
    // A new section makes the preparation commit append a system entry next to the compaction's status.
    add_section(&chat.registry, "extra", true, || async {
        "extra".to_owned()
    });
    chat.faux
        .summary(gated(&Latch::new(), answer("SUMMARY"), None));
    chat.turn(&text("u4", 100), "a4").await;
    events.wait_for("compaction_start").await;
    let batch = events
        .batches
        .lock()
        .iter()
        .find(|batch| {
            batch
                .iter()
                .any(|event| event["type"] == "compaction_start")
        })
        .cloned()
        .unwrap();
    assert_eq!(
        batch
            .iter()
            .map(|event| event["type"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>(),
        ["message_start", "message_end", "compaction_start"]
    );
    events.stream.stop().await;
    let id = chat.compaction_tasks().await[0].id;
    chat.harness.abort_task(id, ctx()).await.unwrap();
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn keeps_a_background_summary_queued_through_a_retry_backoff_while_a_blocking_compaction_wins(
) {
    let chat = fresh_window(2000).await;
    chat.history().await;
    chat.compaction(background());
    chat.set_retry(2, 300);
    let (summary_gate, summary_reached) = (Latch::new(), Latch::new());
    chat.faux.summary(gated(
        &summary_gate,
        answer("BACKGROUND"),
        Some(&summary_reached),
    ));
    chat.faux.summary_msg(answer("BLOCKING"));
    let failed = Latch::new();
    {
        let failed = failed.clone();
        chat.faux.agent(step(move |_| async move {
            failed.set();
            failure("overloaded")
        }));
    }
    chat.faux.agent_msg(answer("a4"));
    let input = chat
        .root
        .submit(SubmissionDraft::input(text("u4", 100)), ctx())
        .await
        .unwrap();
    failed.wait().await;
    summary_reached.wait().await;
    // During the backoff: the background summary queues, and the thresholds drop so the retry blocks.
    let (harness, root) = (chat.harness.clone(), chat.root.clone());
    wait_for(|| {
        let (harness, root) = (harness.clone(), root.clone());
        async move {
            let live = harness
                .session()
                .snapshot_as::<pi_durable::harness::live::LiveState>(
                    pi_durable::harness::live::live_doc(),
                    root.id,
                    ctx(),
                )
                .await
                .unwrap()
                .unwrap_or_default();
            live.generation
                .is_some_and(|generation| generation.retry.is_some())
        }
    })
    .await;
    let background_task = chat.compaction_tasks().await.remove(0);
    summary_gate.set();
    let submission = chat.placed(background_task.id).await;
    assert_eq!(
        submission.status(ctx()).await.unwrap().status,
        SubmissionStatus::Queued
    );
    chat.compaction(policy(true, 1500, 50, 1000));
    assert_eq!(
        input.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    assert!(
        first_user_text(&chat.faux.agent_requests().last().unwrap().messages).contains("BLOCKING")
    );
    let settled = submission.wait(ctx()).await.unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("stale"))
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn summarizes_the_previous_summary_in_a_second_compaction() {
    let chat = fresh().await;
    chat.history().await;
    chat.faux.summary_msg(answer("FIRST"));
    let id = chat.compact().await;
    chat.outcome(id).await;
    chat.turn(&text("u4", 100), &text("a4", 100)).await;
    chat.turn(&text("u5", 100), &text("a5", 100)).await;
    chat.faux.summary_msg(answer("SECOND"));
    let id = chat.compact().await;
    chat.outcome(id).await;
    let prompt = user_text(&chat.faux.summary_requests()[1].messages[1]);
    assert!(
        prompt.starts_with(
            "<conversation>\n[User]: The conversation history before this point was compacted"
        ),
        "{prompt}"
    );
    assert!(prompt.contains("FIRST"));
    assert!(first_user_text(&chat.messages().await).contains("SECOND"));
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn leaves_no_usage_submission_or_summary_when_the_classifying_commit_fails_which_fails_the_harness(
) {
    let storage = ControlledStorage::new();
    let mut options = OpenOptions::new();
    options.storage = storage.clone();
    let chat = fresh_with(options).await;
    chat.history().await;
    let before = chat.usage().await;
    {
        let storage = storage.clone();
        chat.faux.summary(step(move |_| async move {
            storage.fail_next_commit(pi_durable::Error::msg("disk gone"));
            answer("SUMMARY")
        }));
    }
    let id = chat.compact().await;
    match chat.harness.session().closed().await {
        SessionEnd::Failed(error) => assert_eq!(error.to_string(), "disk gone"),
        SessionEnd::Closed => panic!("the session closed without failing"),
    }
    chat.harness.close(ctx()).await.unwrap();
    // Nothing of the failed commit landed: the task is still live, without usage, entry, or submission.
    storage.reopen();
    assert!(storage
        .submission_by_request(chat.root.id, &format!("compaction:{id}"), ctx())
        .await
        .unwrap()
        .is_none());
    let task = storage.task(id, ctx()).await.unwrap().unwrap();
    assert_ne!(task.state.status(), TaskStatus::Terminal);
    let reopened = chat.reopen(storage.clone()).await;
    assert_eq!(reopened.usage().await, before);
    assert!(!has_compaction(&reopened.kinds().await));
    reopened.harness.close(ctx()).await.unwrap();
}

// ─── Blocking and manual compaction together ──────────────────────────────

/// A run whose generation waits on a blocking compaction whose summary is held; returns the input, the gate and the
/// compaction's task id.
async fn blocking_run(
    chat: &Chat,
) -> (
    pi_durable::harness::Submission,
    Latch,
    pi_durable::ids::TaskId,
) {
    chat.history().await;
    chat.compaction(blocking());
    let (gate, reached) = (Latch::new(), Latch::new());
    chat.faux
        .summary(gated(&gate, answer("BLOCKING"), Some(&reached)));
    let input = chat
        .root
        .submit(SubmissionDraft::input(text("u4", 200)), ctx())
        .await
        .unwrap();
    reached.wait().await;
    let blocking = chat.compaction_tasks().await.remove(0);
    (input, gate, blocking.id)
}

#[tokio::test]
async fn places_a_manual_summary_selected_before_the_blocking_one_landed_its_equal_cut_replaces_it()
{
    let chat = fresh_window(1000).await;
    let (input, gate, _) = blocking_run(&chat).await;
    // Selected from the same context as the blocking compaction, so it cuts at the same entry.
    chat.faux.summary_msg(answer("MANUAL"));
    let manual = chat.compact().await;
    let submission = chat.placed(manual).await;
    assert_eq!(
        submission.status(ctx()).await.unwrap().status,
        SubmissionStatus::Queued
    );
    chat.faux.agent_msg(answer("a4"));
    gate.set();
    assert_eq!(
        input.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    // The request after the blocking compaction used its summary; the manual one landed at the final boundary.
    assert!(
        first_user_text(&chat.faux.agent_requests().last().unwrap().messages).contains("BLOCKING")
    );
    assert_eq!(
        submission.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    let markers: Vec<_> = all_entries(&chat.root)
        .await
        .into_iter()
        .filter(|record| record.kind == "pi.compaction")
        .collect();
    assert_eq!(markers.len(), 2);
    assert_eq!(markers[1].head, markers[0].head);
    let messages = chat.messages().await;
    assert!(first_user_text(&messages).contains("MANUAL"));
    assert!(!messages
        .iter()
        .any(|message| user_text(message).contains("BLOCKING")));
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn finds_nothing_to_compact_for_a_manual_compaction_selected_after_the_blocking_summary_landed(
) {
    let chat = fresh_window(1000).await;
    let (input, gate, _) = blocking_run(&chat).await;
    let (answer_gate, answer_reached) = (Latch::new(), Latch::new());
    chat.faux
        .agent(gated(&answer_gate, answer("a4"), Some(&answer_reached)));
    gate.set();
    answer_reached.wait().await;
    let id = chat.compact().await;
    assert_eq!(chat.result_json(id).await, json!({}));
    assert_eq!(chat.faux.summary_requests().len(), 1);
    answer_gate.set();
    assert_eq!(
        input.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn aborts_the_run_and_both_compactions_on_esc_and_appends_nothing() {
    let chat = fresh_window(1000).await;
    let (input, _gate, blocking_id) = blocking_run(&chat).await;
    let manual_reached = Latch::new();
    chat.faux.summary(gated(
        &Latch::new(),
        answer("MANUAL"),
        Some(&manual_reached),
    ));
    let manual = chat.compact().await;
    manual_reached.wait().await;
    assert_eq!(
        chat.live()
            .await
            .compactions
            .unwrap()
            .iter()
            .map(|status| status.blocking)
            .collect::<Vec<_>>(),
        [true, false]
    );
    chat.root.abort(ctx(), Default::default()).await.unwrap();
    let settled = input.wait(ctx()).await.unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("aborted"))
    );
    assert!(matches!(
        chat.outcome(blocking_id).await,
        TaskOutcome::Aborted { .. }
    ));
    assert!(matches!(
        chat.outcome(manual).await,
        TaskOutcome::Aborted { .. }
    ));
    let state = chat.live().await;
    assert!(state.compactions.is_none());
    assert!(state.run.is_none());
    assert!(!has_compaction(&chat.kinds().await));
    assert!(chat
        .harness
        .inspect(ctx())
        .await
        .unwrap()
        .submissions
        .is_empty());
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn places_a_summary_that_survived_esc_at_the_next_submission_before_its_input() {
    let chat = fresh().await;
    chat.history().await;
    let reached = Latch::new();
    chat.faux
        .agent(gated(&Latch::new(), answer("never"), Some(&reached)));
    let busy = chat
        .root
        .submit(SubmissionDraft::input("busy"), ctx())
        .await
        .unwrap();
    reached.wait().await;
    chat.faux.summary_msg(answer("SUMMARY"));
    let id = chat.compact().await;
    let submission = chat.placed(id).await;
    chat.root.abort(ctx(), Default::default()).await.unwrap();
    let settled = busy.wait(ctx()).await.unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("aborted"))
    );
    assert_eq!(
        submission.status(ctx()).await.unwrap().status,
        SubmissionStatus::Queued
    );
    chat.turn("u5", "a5").await;
    assert_eq!(
        submission.status(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    let request = chat.faux.agent_requests().last().unwrap().messages.clone();
    assert!(first_user_text(&request).contains("SUMMARY"));
    assert!(request.iter().any(|message| user_text(message) == "u5"));
    let tail: Vec<String> = all_entries(&chat.root)
        .await
        .iter()
        .rev()
        .take(4)
        .rev()
        .map(|record| record.kind.clone())
        .collect();
    assert_eq!(
        tail,
        ["pi.compaction", "pi.user", "pi.system", "pi.assistant"]
    );
    chat.harness.close(ctx()).await.unwrap();
}

// ─── Pinning, silent overflow and late policy changes ─────────────────────

#[tokio::test]
async fn keeps_the_pinned_model_through_a_retry_and_advances_the_live_attempt() {
    let mut options = OpenOptions::new();
    options.models = vec![
        ModelSpec {
            id: "faux-1",
            context_window: 100_000,
            max_tokens: 900,
        },
        ModelSpec {
            id: "faux-2",
            context_window: 100_000,
            max_tokens: 900,
        },
    ];
    let chat = fresh_with(options).await;
    chat.history().await;
    let attempt = Arc::new(Mutex::new(None));
    {
        let root = chat.root.clone();
        chat.faux.summary(step(move |_| async move {
            // Switched during the attempt: the retry still uses the pinned model.
            root.configure(
                pi_durable::harness::AgentChange {
                    model: pi_durable::harness::Change::Set(pi_durable::harness::ModelRef::new(
                        "faux", "faux-2",
                    )),
                    ..Default::default()
                },
                ctx(),
            )
            .await
            .unwrap();
            failure("overloaded")
        }));
    }
    {
        let (harness, root, attempt) = (chat.harness.clone(), chat.root.clone(), attempt.clone());
        chat.faux.summary(step(move |_| async move {
            let live = harness
                .session()
                .snapshot_as::<pi_durable::harness::live::LiveState>(
                    pi_durable::harness::live::live_doc(),
                    root.id,
                    ctx(),
                )
                .await
                .unwrap()
                .unwrap_or_default();
            *attempt.lock() = live
                .compactions
                .and_then(|list| list.first().map(|status| status.attempt));
            answer("SUMMARY")
        }));
    }
    let id = chat.compact().await;
    assert!(matches!(
        chat.outcome(id).await,
        TaskOutcome::Completed { .. }
    ));
    assert_eq!(
        chat.faux
            .summary_requests()
            .iter()
            .map(|request| request.model.clone())
            .collect::<Vec<_>>(),
        ["faux-1", "faux-1"]
    );
    assert_eq!(*attempt.lock(), Some(2));
    let usage = chat.usage_state().await;
    assert_eq!(
        usage["models"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["faux/faux-1"]
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn shows_a_late_joiner_a_compaction_that_is_summarizing() {
    let chat = fresh().await;
    chat.history().await;
    let reached = Latch::new();
    chat.faux
        .summary(gated(&Latch::new(), answer("SUMMARY"), Some(&reached)));
    let id = chat.compact().await;
    reached.wait().await;
    let stream = chat.root.watch_events(ctx()).await.unwrap();
    assert_eq!(
        stream.snapshot["compactions"],
        json!([{"taskId": id, "reason": "manual", "blocking": false, "attempt": 1}])
    );
    stream.stop().await;
    chat.harness.abort_task(id, ctx()).await.unwrap();
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn treats_silent_overflow_as_an_ordinary_answer() {
    for (name, response) in [
        ("a stop whose input exceeds the window", answer("fine")),
        (
            "a length stop that fills the window without output",
            assistant_with("", &[], "length"),
        ),
    ] {
        let chat = fresh_window(300).await;
        chat.history().await;
        // No cut exists, so only overflow classification could compact (see the file header).
        chat.compaction(policy(true, 0, 100_000, 0));
        chat.faux.agent_msg(response);
        let input = chat
            .root
            .submit(SubmissionDraft::input("go"), ctx())
            .await
            .unwrap();
        assert_eq!(
            input.wait(ctx()).await.unwrap().status,
            SubmissionStatus::Done,
            "{name}"
        );
        let last = all_entries(&chat.root).await.pop().unwrap();
        let message = &last.model.as_ref().unwrap()[0];
        assert!(message["usage"]["input"].as_u64().unwrap() >= 300, "{name}");
        assert_eq!(chat.faux.summary_requests().len(), 0, "{name}");
        chat.harness.close(ctx()).await.unwrap();
    }
}

#[tokio::test]
async fn sends_the_request_when_a_blocking_compaction_finds_nothing_under_a_policy_changed_after_preparation(
) {
    let chat = fresh_window(1000).await;
    chat.history().await;
    chat.compaction(blocking());
    let changed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let (changed, settings) = (changed.clone(), chat.settings.clone());
        add_section(&chat.registry, "policy", true, move || {
            let (changed, settings) = (changed.clone(), settings.clone());
            async move {
                // Rendering runs after preparation read the policy; the compaction reads this one.
                if !changed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    settings.lock().compaction = policy(true, 300, 100_000, 0);
                }
                "p".to_owned()
            }
        });
    }
    chat.turn(&text("u4", 200), "a4").await;
    assert!(chat.compaction_tasks().await.is_empty());
    assert_eq!(chat.faux.summary_requests().len(), 0);
    assert!(!has_compaction(&chat.kinds().await));
    chat.harness.close(ctx()).await.unwrap();
}

// ─── Blocked compaction ───────────────────────────────────────────────────

#[tokio::test]
async fn survives_reopen_blocked_and_is_orphaned_on_abort_with_its_status_removed() {
    let storage = memory_storage();
    let mut options = OpenOptions::new();
    options.storage = storage.clone();
    let chat = fresh_with(options).await;
    // A compaction stored by a newer version than this process registers, for example after a downgrade.
    let newer = define_task(
        "pi.compaction",
        2,
        |_| Ok(json!({"phase": "select"})),
        |_task, runtime, context| async move {
            runtime
                .commit(
                    |_, _| async { Ok(Some(NextTaskState::aborted(None))) },
                    &context,
                )
                .await
        },
    )
    .phase("select", |_task, _runtime, _context| async { Ok(()) })
    .build();
    let root = chat.root.id;
    let id = chat
        .root
        .commit(
            move |tx| async move {
                let task_id = tx
                    .create_task(
                        &newer,
                        json!({"reason": "manual"}),
                        TaskOptions::new(TaskOwnership::Conversation),
                    )
                    .await?;
                update_live(&tx, root, |live| {
                    live.compactions = Some(vec![pi_durable::harness::live::CompactionStatus {
                        task_id,
                        reason: pi_durable::harness::CompactionReason::Manual,
                        blocking: false,
                        attempt: 1,
                        retry: None,
                    }]);
                })
                .await?;
                Ok(task_id)
            },
            ctx(),
        )
        .await
        .unwrap();
    chat.harness.close(ctx()).await.unwrap();
    storage.reopen();
    let chat = chat.reopen(storage.clone()).await;
    let events = Events::watch(&chat.root).await;
    let inspection = chat.harness.inspect(ctx()).await.unwrap();
    let state = &inspection
        .tasks
        .iter()
        .find(|task| task.record.id == id)
        .unwrap()
        .state;
    assert_eq!(
        *state,
        TaskInspectionState::Blocked {
            reason: pi_durable::harness::BlockedReason::TaskTooOld,
            error: None
        }
    );
    chat.harness.abort_task(id, ctx()).await.unwrap();
    assert_eq!(
        chat.outcome(id).await,
        TaskOutcome::Orphaned {
            reason: "task_too_old".into()
        }
    );
    assert!(chat.live().await.compactions.is_none());
    events.wait_for("compaction_end").await;
    events.stream.stop().await;
    chat.harness.close(ctx()).await.unwrap();
}

// ─── Context contributions ────────────────────────────────────────────────

#[tokio::test]
async fn applies_edits_carried_by_an_older_head_marker_in_the_range() {
    let chat = fresh().await;
    let root = chat.root.id;
    let ids = chat
        .root
        .commit(
            move |tx| async move {
                let note = |text: &str| {
                    let mut draft = EntryDraft::new("app.note");
                    draft.model = Some(vec![user(text)]);
                    draft
                };
                let a = tx.append_entry(root, note("a")).await?;
                let b = tx.append_entry(root, note("b")).await?;
                // An older marker that omits b, then a newer one whose range still contains the older marker.
                let mut older = EntryDraft::new("app.head");
                older.head = Some(pi_durable::types::DraftHead::Entry(a.id));
                older.edits = Some(vec![ContextEdit {
                    target: b.id,
                    action: ContextEditAction::Omit,
                    messages: None,
                }]);
                tx.append_entry(root, older).await?;
                let c = tx.append_entry(root, note("c")).await?;
                let mut newer = EntryDraft::new("app.head");
                newer.head = Some(pi_durable::types::DraftHead::Entry(a.id));
                newer.model = Some(vec![user("H")]);
                tx.append_entry(root, newer).await?;
                Ok((a.id, b.id, c.id))
            },
            ctx(),
        )
        .await
        .unwrap();
    let view = chat.root.context(ctx(), None).await.unwrap();
    assert_eq!(
        view.entries[1..]
            .iter()
            .map(|record| record.id)
            .collect::<Vec<_>>(),
        [ids.0, ids.1, ids.2]
    );
    assert_eq!(
        view.contributions
            .iter()
            .map(|messages| messages.iter().map(user_text).collect::<Vec<_>>())
            .collect::<Vec<_>>(),
        [vec!["H"], vec!["a"], vec![], vec!["c"]]
    );
    assert_eq!(
        view.messages.iter().map(user_text).collect::<Vec<_>>(),
        ["H", "a", "c"]
    );
    // The summarizer sees the same contributions: the omitted entry stays out.
    chat.compaction(policy(false, 1000, 1, 0));
    chat.faux.summary_msg(answer("SUMMARY"));
    let id = chat.compact().await;
    chat.outcome(id).await;
    let prompt = user_text(&chat.faux.summary_requests()[0].messages[1]);
    assert!(
        prompt.contains("<conversation>\n[User]: H\n\n[User]: a\n</conversation>"),
        "{prompt}"
    );
    chat.harness.close(ctx()).await.unwrap();
}

// ─── Recovery ─────────────────────────────────────────────────────────────

async fn first() -> (Chat, Arc<pi_durable::storage::MemoryStorage>) {
    let storage = memory_storage();
    let mut options = OpenOptions::new();
    options.storage = storage.clone();
    let chat = fresh_with(options).await;
    chat.history().await;
    (chat, storage)
}

async fn restart(chat: Chat, storage: &Arc<pi_durable::storage::MemoryStorage>) -> Chat {
    chat.harness.close(ctx()).await.unwrap();
    storage.reopen();
    chat.reopen(storage.clone()).await
}

#[tokio::test]
async fn repeats_nothing_after_reopen_once_the_summary_is_placed() {
    let (chat, storage) = first().await;
    chat.faux.summary_msg(answer("SUMMARY"));
    let id = chat.compact().await;
    chat.outcome(id).await;
    let entries = all_entries(&chat.root).await;
    let usage = chat.usage_state().await;
    let chat = restart(chat, &storage).await;
    chat.harness.wait_for_idle(ctx()).await.unwrap();
    assert_eq!(chat.faux.summary_requests().len(), 1);
    assert_eq!(all_entries(&chat.root).await, entries);
    assert_eq!(chat.usage_state().await, usage);
    let inspection = chat.harness.inspect(ctx()).await.unwrap();
    assert!(inspection.tasks.is_empty() && inspection.submissions.is_empty());
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_an_overflow_run_with_its_text_when_its_compaction_fails_after_reopen() {
    let (chat, storage) = first().await;
    chat.compaction(policy(true, 1000, 150, 0));
    let reached = Latch::new();
    chat.faux
        .summary(gated(&Latch::new(), answer("SUMMARY"), Some(&reached)));
    chat.faux.agent_msg(failure(OVERFLOW));
    let input = chat
        .root
        .submit(SubmissionDraft::input(text("u4", 100)), ctx())
        .await
        .unwrap();
    reached.wait().await;
    let generation = chat.live().await.run.unwrap().task_id;
    let state = chat
        .harness
        .get_task(generation, ctx())
        .await
        .unwrap()
        .unwrap()
        .state;
    assert_eq!(state.status(), TaskStatus::Waiting);
    let checkpoint = match &state {
        pi_durable::types::TaskState::Waiting { checkpoint, .. } => checkpoint.clone(),
        _ => unreachable!(),
    };
    assert_eq!(
        (checkpoint["phase"].clone(), checkpoint["overflow"].clone()),
        (json!("prepare"), json!(OVERFLOW))
    );
    let chat = restart(chat, &storage).await;
    chat.faux.summary_msg(failure("bad request"));
    let settled = chat
        .harness
        .submission(input.id, ctx())
        .await
        .unwrap()
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref(), settled.detail),
        (
            SubmissionStatus::Unanswered,
            Some("model_error"),
            Some(json!(OVERFLOW))
        )
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reruns_select_and_its_hook_after_a_crash_in_select() {
    let (chat, storage) = first().await;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reached = Latch::new();
    {
        let (calls, reached) = (calls.clone(), reached.clone());
        add_compaction_hook(
            &chat.registry,
            compaction_hook_with_context(move |_, _, hook_context| {
                let (calls, reached) = (calls.clone(), reached.clone());
                async move {
                    if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                        reached.set();
                        return aborted(&hook_context).await;
                    }
                    Ok(None)
                }
            }),
        );
    }
    let id = chat.compact().await;
    reached.wait().await;
    let chat = restart(chat, &storage).await;
    chat.faux.summary_msg(answer("SUMMARY"));
    assert!(matches!(
        chat.outcome(id).await,
        TaskOutcome::Completed { .. }
    ));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn resends_an_interrupted_summarization_once_and_counts_only_the_answered_attempt() {
    let (chat, storage) = first().await;
    let reached = Latch::new();
    chat.faux
        .summary(gated(&Latch::new(), answer("SUMMARY"), Some(&reached)));
    let id = chat.compact().await;
    reached.wait().await;
    let before = chat.usage().await;
    let state = chat
        .harness
        .get_task(id, ctx())
        .await
        .unwrap()
        .unwrap()
        .state;
    match &state {
        pi_durable::types::TaskState::Running { checkpoint } => {
            assert_eq!(checkpoint["phase"], "summarize")
        }
        other => panic!("{other:?}"),
    }
    let chat = restart(chat, &storage).await;
    chat.faux.summary_msg(answer("SUMMARY"));
    assert!(matches!(
        chat.outcome(id).await,
        TaskOutcome::Completed { .. }
    ));
    let requests = chat.faux.summary_requests();
    assert_eq!(requests.len(), 2);
    let strip = |messages: &[Value]| -> Vec<Value> {
        messages
            .iter()
            .map(|message| {
                let mut message = message.clone();
                message.as_object_mut().unwrap().remove("timestamp");
                message
            })
            .collect()
    };
    assert_eq!(strip(&requests[1].messages), strip(&requests[0].messages));
    let usage = chat.usage().await;
    assert!(usage["input"].as_u64().unwrap() > before["input"].as_u64().unwrap());
    assert_eq!(
        usage["output"].as_u64().unwrap() - before["output"].as_u64().unwrap(),
        2
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn resumes_a_retry_backoff_after_reopen() {
    let (chat, storage) = first().await;
    let mut now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    *chat.now.lock() = Some(now);
    chat.set_retry(2, 60_000);
    chat.faux.summary_msg(failure("overloaded"));
    let id = chat.compact().await;
    let (harness, root) = (chat.harness.clone(), chat.root.clone());
    wait_for(|| {
        let (harness, root) = (harness.clone(), root.clone());
        async move {
            let live = harness
                .session()
                .snapshot_as::<pi_durable::harness::live::LiveState>(
                    pi_durable::harness::live::live_doc(),
                    root.id,
                    ctx(),
                )
                .await
                .unwrap()
                .unwrap_or_default();
            live.compactions
                .and_then(|list| list.first().cloned())
                .is_some_and(|status| status.retry.is_some())
        }
    })
    .await;
    let state = chat
        .harness
        .get_task(id, ctx())
        .await
        .unwrap()
        .unwrap()
        .state;
    match &state {
        pi_durable::types::TaskState::Running { checkpoint }
        | pi_durable::types::TaskState::Pending { checkpoint } => {
            assert_eq!(
                (checkpoint["phase"].clone(), checkpoint["attempt"].clone()),
                (json!("retry"), json!(1))
            );
        }
        other => panic!("{other:?}"),
    }
    chat.harness.close(ctx()).await.unwrap();
    now += 120_000;
    *chat.now.lock() = Some(now);
    storage.reopen();
    let chat = chat.reopen(storage.clone()).await;
    chat.faux.summary_msg(answer("SUMMARY"));
    assert!(matches!(
        chat.outcome(id).await,
        TaskOutcome::Completed { .. }
    ));
    assert_eq!(chat.faux.summary_requests().len(), 2);
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn keeps_a_generation_waiting_on_its_blocking_compaction_across_reopen() {
    let (chat, storage) = first().await;
    let reached = Latch::new();
    chat.faux
        .summary(gated(&Latch::new(), answer("SUMMARY"), Some(&reached)));
    // The faux model window is 100k; this blocking threshold needs the policy to leave only 700 tokens.
    chat.compaction(policy(true, 100_000 - 700, 150, 0));
    let input = chat
        .root
        .submit(SubmissionDraft::input(text("u4", 200)), ctx())
        .await
        .unwrap();
    reached.wait().await;
    let chat = restart(chat, &storage).await;
    chat.faux.summary_msg(answer("SUMMARY"));
    chat.faux.agent_msg(answer("a4"));
    let settled = chat
        .harness
        .submission(input.id, ctx())
        .await
        .unwrap()
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    let kinds = chat.kinds().await;
    assert_eq!(
        kinds[kinds.len() - 3..],
        ["pi.compaction", "pi.system", "pi.assistant"]
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn keeps_a_queued_summary_across_reopen_and_places_it_at_the_next_boundary() {
    let (chat, storage) = first().await;
    let reached = Latch::new();
    chat.faux
        .agent(gated(&Latch::new(), answer("never"), Some(&reached)));
    let input = chat
        .root
        .submit(SubmissionDraft::input("busy"), ctx())
        .await
        .unwrap();
    reached.wait().await;
    chat.faux.summary_msg(answer("SUMMARY"));
    let id = chat.compact().await;
    let submission_id = chat.placed(id).await.id;
    let chat = restart(chat, &storage).await;
    chat.faux.agent_msg(answer("answered"));
    assert_eq!(
        chat.harness
            .submission(input.id, ctx())
            .await
            .unwrap()
            .unwrap()
            .wait(ctx())
            .await
            .unwrap()
            .status,
        SubmissionStatus::Done
    );
    assert_eq!(
        chat.harness
            .submission(submission_id, ctx())
            .await
            .unwrap()
            .unwrap()
            .wait(ctx())
            .await
            .unwrap()
            .status,
        SubmissionStatus::Done
    );
    chat.harness.close(ctx()).await.unwrap();
}

// ─── Compaction and the inbox ─────────────────────────────────────────────

async fn queued_summary(chat: &Chat, content: &str) -> pi_durable::harness::Submission {
    chat.faux.summary_msg(answer(content));
    let id = chat.compact().await;
    chat.placed(id).await
}

async fn busy(chat: &Chat, reply: Value) -> (pi_durable::harness::Submission, Latch) {
    let (gate, reached) = (Latch::new(), Latch::new());
    chat.faux.agent(gated(&gate, reply, Some(&reached)));
    let input = chat
        .root
        .submit(SubmissionDraft::input("busy"), ctx())
        .await
        .unwrap();
    reached.wait().await;
    (input, gate)
}

#[tokio::test]
async fn places_a_reset_queued_after_the_summary_last_and_makes_a_summary_queued_after_a_reset_stale(
) {
    for order in ["summary first", "reset first"] {
        let chat = fresh().await;
        chat.history().await;
        let (input, gate) = busy(&chat, answer("done")).await;
        let submission;
        if order == "summary first" {
            submission = queued_summary(&chat, "SUMMARY").await;
            chat.root.reset(None, ctx()).await.unwrap();
        } else {
            chat.root.reset(None, ctx()).await.unwrap();
            submission = queued_summary(&chat, "SUMMARY").await;
        }
        gate.set();
        input.wait(ctx()).await.unwrap();
        let settled = submission.wait(ctx()).await.unwrap();
        let expected = if order == "summary first" {
            SubmissionStatus::Done
        } else {
            SubmissionStatus::Unanswered
        };
        assert_eq!(settled.status, expected, "{order}");
        assert_eq!(chat.kinds().await.last().unwrap(), "pi.reset", "{order}");
        assert_eq!(
            chat.root
                .context(ctx(), None)
                .await
                .unwrap()
                .head
                .unwrap()
                .kind,
            "pi.reset",
            "{order}"
        );
        chat.harness.close(ctx()).await.unwrap();
    }
}

#[tokio::test]
async fn places_a_summary_left_queued_by_a_failed_run_at_the_next_submission_before_its_input() {
    let chat = fresh().await;
    chat.history().await;
    let (input, gate) = busy(&chat, failure("bad request")).await;
    let submission = queued_summary(&chat, "SUMMARY").await;
    gate.set();
    assert_eq!(
        input.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Unanswered
    );
    assert_eq!(
        submission.status(ctx()).await.unwrap().status,
        SubmissionStatus::Queued
    );
    chat.turn("again", "ok").await;
    assert_eq!(
        submission.status(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    let request = chat.faux.agent_requests().last().unwrap().messages.clone();
    assert!(first_user_text(&request).contains("SUMMARY"));
    assert!(request.iter().any(|message| user_text(message) == "again"));
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn keeps_the_full_retry_budget_after_an_overflow_compaction() {
    let chat = fresh().await;
    chat.history().await;
    chat.compaction(policy(true, 1000, 150, 0));
    chat.faux.summary_msg(answer("SUMMARY"));
    for message in [
        failure("prompt is too long"),
        failure("overloaded"),
        failure("overloaded"),
        answer("finally"),
    ] {
        chat.faux.agent_msg(message);
    }
    let input = chat
        .root
        .submit(SubmissionDraft::input(text("u4", 100)), ctx())
        .await
        .unwrap();
    assert_eq!(
        input.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn loses_an_application_edit_placed_while_a_compaction_summarizes() {
    let chat = fresh().await;
    chat.history().await;
    let u1 = all_entries(&chat.root).await[0].id;
    let (gate, reached) = (Latch::new(), Latch::new());
    chat.faux
        .summary(gated(&gate, answer("SUMMARY"), Some(&reached)));
    let id = chat.compact().await;
    reached.wait().await;
    let mut redact = EntryDraft::new("app.redact");
    redact.edits = Some(vec![ContextEdit {
        target: u1,
        action: ContextEditAction::Replace,
        messages: Some(vec![user("REDACTED")]),
    }]);
    chat.root
        .submit(SubmissionDraft::write(redact), ctx())
        .await
        .unwrap();
    gate.set();
    chat.outcome(id).await;
    // The summary was made from the unredacted entry, and the edit's target left the range.
    assert!(user_text(&chat.faux.summary_requests()[0].messages[1]).contains("[User]: u1 "));
    assert!(!chat
        .messages()
        .await
        .iter()
        .any(|message| user_text(message) == "REDACTED"));
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn keeps_the_kept_entries_mounted_in_the_conversation_view() {
    let chat = fresh().await;
    chat.history().await;
    let state = chat.root.view_state(ctx()).await.unwrap();
    chat.faux.summary_msg(answer("SUMMARY"));
    let id = chat.compact().await;
    chat.outcome(id).await;
    let probe = {
        let state = &state;
        move || state.value().unwrap()["entries"][0]["kind"] == "pi.compaction"
    };
    wait_for(|| {
        let done = probe();
        async move { done }
    })
    .await;
    let view = chat.root.context(ctx(), None).await.unwrap();
    assert_eq!(
        state.value().unwrap()["entries"],
        serde_json::to_value(&view.entries).unwrap()
    );
    state.dispose();
    chat.harness.close(ctx()).await.unwrap();
}
