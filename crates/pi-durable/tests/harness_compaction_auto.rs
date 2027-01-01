//! Port of `test/harness-compaction.test.ts`, part 2: background and blocking threshold compaction, overflow
//! compaction, estimates and interactions, events and live status, edge cases, blocking and manual compaction
//! together, pinning and late policy changes. See `harness_compaction` for the cases dropped across all parts.
//!
//! Part-specific deviations:
//! - "treats silent overflow as an ordinary answer": the TS case puts the thresholds out of reach with
//!   `reserveTokens: -100000`; Rust policy fields are unsigned, so the policy keeps `keepRecentTokens: 100_000`
//!   (no cut exists) instead.

mod harness_compaction_support;
mod harness_more_support;
mod harness_support;

use std::sync::Arc;

use harness_compaction_support::*;
use harness_more_support::{add_tool, tool, Latch};
use harness_support::*;
use pi_durable::harness::{
    define_task, CompactionDecision, CompactionReason, NextTaskState, SubmissionDraft,
    ToolExecutionResult,
};
use pi_durable::types::{
    SubmissionStatus, TaskOptions, TaskOutcome, TaskOwnership, TaskState, TaskStatus,
};
use serde_json::{json, Value};

fn background() -> pi_durable::harness::PartialCompactionPolicy {
    policy(true, 500, 150, 1000)
}

fn blocking() -> pi_durable::harness::PartialCompactionPolicy {
    policy(true, 300, 150, 0)
}

async fn state_of(chat: &Chat, id: pi_durable::ids::TaskId) -> TaskState {
    chat.harness
        .get_task(id, ctx())
        .await
        .unwrap()
        .unwrap()
        .state
}

fn waiting_on(state: &TaskState) -> Vec<pi_durable::ids::TaskId> {
    match state {
        TaskState::Waiting { on, .. } => on.clone(),
        other => panic!("not waiting: {other:?}"),
    }
}

fn checkpoint_of(state: &TaskState) -> Value {
    match state {
        TaskState::Pending { checkpoint }
        | TaskState::Running { checkpoint }
        | TaskState::Waiting { checkpoint, .. } => checkpoint.clone(),
        other => panic!("no checkpoint: {other:?}"),
    }
}

async fn expect_unanswered(submission: &pi_durable::harness::Submission, reason: &str) {
    let record = submission.status(ctx()).await.unwrap();
    assert_eq!(
        (record.status, record.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some(reason))
    );
}

fn has_compaction(kinds: &[String]) -> bool {
    kinds.iter().any(|kind| kind == "pi.compaction")
}

// ─── Background threshold compaction ──────────────────────────────────────

#[tokio::test]
async fn starts_above_the_background_threshold_without_blocking_the_run_idle_waits_and_esc_ignore_it(
) {
    let chat = fresh_window(2000).await;
    chat.history().await;
    chat.compaction(background());
    let (gate, reached) = (Latch::new(), Latch::new());
    chat.faux
        .summary(gated(&gate, answer("SUMMARY"), Some(&reached)));
    chat.turn(&text("u4", 100), &text("a4", 100)).await;
    reached.wait().await;
    let task = chat.compaction_tasks().await.remove(0);
    assert!(task.background);
    assert_eq!(task.input["reason"], "threshold");
    assert!(task.owner.is_none());
    assert_eq!(
        serde_json::to_value(chat.live().await.compactions).unwrap(),
        json!([{"taskId": task.id, "reason": "threshold", "blocking": false, "attempt": 1}])
    );
    // Background work: neither conversation idle nor Esc waits for or stops it.
    chat.root.wait_for_idle(ctx()).await.unwrap();
    chat.root.abort(ctx(), Default::default()).await.unwrap();
    assert_eq!(state_of(&chat, task.id).await.status(), TaskStatus::Running);
    gate.set();
    assert!(matches!(
        chat.outcome(task.id).await,
        TaskOutcome::Completed { .. }
    ));
    assert_eq!(chat.kinds().await.last().unwrap(), "pi.compaction");
    assert!(first_user_text(&chat.messages().await).contains("SUMMARY"));
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn does_not_start_background_compaction_when_disabled_without_background_tokens_or_without_a_cut(
) {
    for (name, setting) in [
        ("disabled", policy(false, 500, 150, 1000)),
        ("backgroundTokens is 0", policy(true, 500, 150, 0)),
        ("there is no cut", policy(true, 500, 100_000, 1000)),
    ] {
        let chat = fresh_window(2000).await;
        chat.history().await;
        chat.compaction(setting);
        chat.turn(&text("u4", 100), &text("a4", 100)).await;
        assert!(chat.compaction_tasks().await.is_empty(), "{name}");
        assert_eq!(chat.faux.summary_requests().len(), 0, "{name}");
        chat.harness.close(ctx()).await.unwrap();
    }
}

#[tokio::test]
async fn does_not_start_while_another_compaction_is_listed() {
    let chat = fresh_window(2000).await;
    chat.history().await;
    let reached = Latch::new();
    chat.faux
        .summary(gated(&Latch::new(), answer("SUMMARY"), Some(&reached)));
    let manual = chat.compact().await;
    reached.wait().await;
    chat.compaction(background());
    chat.turn(&text("u4", 100), &text("a4", 100)).await;
    assert_eq!(
        chat.compaction_tasks()
            .await
            .iter()
            .map(|task| task.id)
            .collect::<Vec<_>>(),
        [manual]
    );
    chat.harness.abort_task(manual, ctx()).await.unwrap();
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn records_a_failure_in_live_the_snapshot_and_compaction_end_until_a_summary_is_produced() {
    let chat = fresh_window(2000).await;
    chat.history().await;
    chat.compaction(background());
    let events = Events::watch(&chat.root).await;
    chat.faux.summary_msg(failure("bad request"));
    chat.turn(&text("u4", 100), &text("a4", 100)).await;
    events.wait_for("compaction_end").await;
    let recorded = chat.live().await.compaction_failure.expect("failure");
    assert_eq!(
        (recorded.reason, recorded.error.as_str()),
        (
            CompactionReason::Threshold,
            "Summarization failed: bad request"
        )
    );
    let end = events
        .all()
        .into_iter()
        .find(|event| event["type"] == "compaction_end")
        .unwrap();
    assert_eq!(
        end,
        json!({"type": "compaction_end", "taskId": recorded.task_id, "reason": "threshold", "error": "Summarization failed: bad request"})
    );
    let reopened = chat.root.watch_events(ctx()).await.unwrap();
    assert_eq!(
        reopened.snapshot["compactionFailure"],
        serde_json::to_value(&recorded).unwrap()
    );
    reopened.stop().await;
    // A compaction that produces a summary removes the failure, and ends without an error.
    chat.compaction(manual());
    chat.faux.summary_msg(answer("SUMMARY"));
    let id = chat.compact().await;
    assert!(matches!(
        chat.outcome(id).await,
        TaskOutcome::Completed { .. }
    ));
    assert!(chat.live().await.compaction_failure.is_none());
    let id_json = json!(id);
    let batches = events.batches.clone();
    wait_for(|| {
        let found = batches
            .lock()
            .iter()
            .flatten()
            .any(|event| event["type"] == "compaction_end" && event["taskId"] == id_json);
        async move { found }
    })
    .await;
    let manual_end = events
        .all()
        .into_iter()
        .find(|event| event["type"] == "compaction_end" && event["taskId"] == id_json)
        .unwrap();
    assert!(manual_end.get("error").is_none());
    events.stream.stop().await;
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn stops_through_abort_task_and_conversation_abort_with_background() {
    for stop in ["task", "conversation"] {
        let chat = fresh_window(2000).await;
        chat.history().await;
        chat.compaction(background());
        let reached = Latch::new();
        chat.faux
            .summary(gated(&Latch::new(), answer("SUMMARY"), Some(&reached)));
        chat.turn(&text("u4", 100), &text("a4", 100)).await;
        reached.wait().await;
        let task = chat.compaction_tasks().await.remove(0);
        if stop == "task" {
            chat.harness.abort_task(task.id, ctx()).await.unwrap();
        } else {
            chat.root
                .abort(
                    ctx(),
                    pi_durable::harness::ConversationAbortOptions { background: true },
                )
                .await
                .unwrap();
        }
        assert!(
            matches!(chat.outcome(task.id).await, TaskOutcome::Aborted { .. }),
            "{stop}"
        );
        assert!(chat.live().await.compactions.is_none());
        chat.harness.close(ctx()).await.unwrap();
    }
}

// ─── Blocking threshold compaction ────────────────────────────────────────

#[tokio::test]
async fn waits_for_its_compaction_which_appends_the_summary_before_the_request() {
    let chat = fresh_window(1000).await;
    chat.history().await;
    chat.compaction(blocking());
    // A new section: preparation has a system entry to append, but must not append it before the wait.
    add_section(&chat.registry, "extra", true, || async {
        "EXTRA".to_owned()
    });
    let (gate, reached) = (Latch::new(), Latch::new());
    chat.faux
        .summary(gated(&gate, answer("SUMMARY"), Some(&reached)));
    chat.faux.agent_msg(answer("a4"));
    let input = chat
        .root
        .submit(SubmissionDraft::input(text("u4", 200)), ctx())
        .await
        .unwrap();
    reached.wait().await;
    let child = chat.compaction_tasks().await.remove(0);
    let generation = chat.live().await.run.unwrap().task_id;
    assert_eq!(child.owner, Some(generation));
    assert!(!child.background);
    assert_eq!(child.input["reason"], "threshold");
    let state = state_of(&chat, generation).await;
    assert_eq!(waiting_on(&state), [child.id]);
    let checkpoint = checkpoint_of(&state);
    assert_eq!(
        (
            checkpoint["phase"].clone(),
            checkpoint["attempt"].clone(),
            checkpoint["compacted"].clone()
        ),
        (json!("prepare"), json!(1), json!(child.id))
    );
    assert_eq!(
        serde_json::to_value(chat.live().await.compactions).unwrap(),
        json!([{"taskId": child.id, "reason": "threshold", "blocking": true, "attempt": 1}])
    );
    // Nothing was appended before the wait.
    assert_eq!(chat.kinds().await.last().unwrap(), "pi.user");
    gate.set();
    assert_eq!(
        input.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    assert!(matches!(
        chat.outcome(child.id).await,
        TaskOutcome::Completed { .. }
    ));
    let kinds = chat.kinds().await;
    assert_eq!(
        kinds[kinds.len() - 3..],
        ["pi.compaction", "pi.system", "pi.assistant"]
    );
    let request = chat.faux.agent_requests().last().unwrap().messages.clone();
    assert!(first_user_text(&request).contains("SUMMARY"));
    let systems: Vec<&Value> = request
        .iter()
        .filter(|message| message["role"] == "system")
        .collect();
    assert_eq!(systems.len(), 1);
    assert_eq!(
        systems[0]["sections"],
        json!({"preamble": "You are helpful.", "extra": "<extra>\nEXTRA\n</extra>"})
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn sends_the_request_once_without_a_second_compaction_when_the_kept_part_is_still_above_the_threshold(
) {
    let chat = fresh_window(1000).await;
    chat.history().await;
    chat.compaction(policy(true, 300, 700, 0));
    chat.faux.summary_msg(answer("SUMMARY"));
    chat.turn(&text("u4", 400), "a4").await;
    assert_eq!(chat.faux.summary_requests().len(), 1);
    assert_eq!(
        chat.kinds()
            .await
            .iter()
            .filter(|kind| *kind == "pi.compaction")
            .count(),
        1
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn sends_the_request_anyway_when_its_compaction_declines() {
    let chat = fresh_window(1000).await;
    chat.history().await;
    chat.compaction(blocking());
    decline_hook(&chat.registry);
    chat.turn(&text("u4", 200), "a4").await;
    assert!(!has_compaction(&chat.kinds().await));
    assert_eq!(
        first_user_text(&chat.faux.agent_requests().last().unwrap().messages),
        text("u1", 100)
    );
    assert!(chat.live().await.compaction_failure.is_none());
    chat.harness.close(ctx()).await.unwrap();
}

// A failed compaction leaves a context it judged too large; sending it once filled a 1M window and got an empty
// `length` answer on every turn while the failure stayed invisible.
#[tokio::test]
async fn fails_the_run_with_the_compactions_error_without_a_request_when_its_compaction_fails() {
    let chat = fresh_window(1000).await;
    chat.history().await;
    chat.compaction(blocking());
    chat.faux.summary_msg(failure("bad request"));
    let requests = chat.faux.agent_requests().len();
    let input = chat
        .root
        .submit(SubmissionDraft::input(text("u4", 200)), ctx())
        .await
        .unwrap();
    let settled = input.wait(ctx()).await.unwrap();
    assert_eq!(settled.status, SubmissionStatus::Unanswered);
    assert_eq!(settled.reason.as_deref(), Some("model_error"));
    assert_eq!(
        settled.detail,
        Some(json!(
            "Compaction failed: Summarization failed: bad request"
        ))
    );
    assert_eq!(chat.faux.agent_requests().len(), requests);
    assert_eq!(chat.kinds().await.last().unwrap(), "pi.user");
    let state = chat.live().await;
    assert!(state.compactions.is_none());
    let failure = state.compaction_failure.unwrap();
    assert_eq!(
        (failure.reason, failure.error.as_str()),
        (
            CompactionReason::Threshold,
            "Summarization failed: bad request"
        )
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_the_run_when_its_compaction_is_aborted_directly() {
    let chat = fresh_window(1000).await;
    chat.history().await;
    chat.compaction(blocking());
    let reached = Latch::new();
    chat.faux
        .summary(gated(&Latch::new(), answer("SUMMARY"), Some(&reached)));
    let requests = chat.faux.agent_requests().len();
    let input = chat
        .root
        .submit(SubmissionDraft::input(text("u4", 200)), ctx())
        .await
        .unwrap();
    reached.wait().await;
    let child = chat.compaction_tasks().await.remove(0);
    chat.harness.abort_task(child.id, ctx()).await.unwrap();
    let settled = input.wait(ctx()).await.unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("model_error"))
    );
    assert_eq!(settled.detail, Some(json!("Compaction was aborted")));
    assert_eq!(chat.faux.agent_requests().len(), requests);
    assert!(!has_compaction(&chat.kinds().await));
    // Aborting is not a failure.
    assert!(chat.live().await.compaction_failure.is_none());
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn is_aborted_with_its_generation_by_esc_before_the_generations_abort_handler() {
    let chat = fresh_window(1000).await;
    chat.history().await;
    chat.compaction(blocking());
    let reached = Latch::new();
    chat.faux
        .summary(gated(&Latch::new(), answer("SUMMARY"), Some(&reached)));
    let events = Events::watch(&chat.root).await;
    let input = chat
        .root
        .submit(SubmissionDraft::input(text("u4", 200)), ctx())
        .await
        .unwrap();
    reached.wait().await;
    let child = chat.compaction_tasks().await.remove(0);
    chat.root.abort(ctx(), Default::default()).await.unwrap();
    let settled = input.wait(ctx()).await.unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("aborted"))
    );
    assert!(matches!(
        chat.outcome(child.id).await,
        TaskOutcome::Aborted { .. }
    ));
    events.wait_for("run_end").await;
    let types = events.types();
    let position = |kind: &str| {
        types
            .iter()
            .position(|candidate| candidate == kind)
            .unwrap()
    };
    assert!(
        position("compaction_end") < position("run_end"),
        "{types:?}"
    );
    events.stream.stop().await;
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn blocking_wins_over_a_background_compaction_still_in_flight_which_then_settles_stale() {
    let chat = fresh_window(2000).await;
    chat.history().await;
    chat.compaction(background());
    let (gate, reached) = (Latch::new(), Latch::new());
    chat.faux
        .summary(gated(&gate, answer("BACKGROUND"), Some(&reached)));
    chat.turn(&text("u4", 100), &text("a4", 100)).await;
    reached.wait().await;
    let background_task = chat.compaction_tasks().await.remove(0);
    chat.faux.summary_msg(answer("BLOCKING"));
    chat.turn(&text("u5", 1000), "a5").await;
    assert!(first_user_text(&chat.messages().await).contains("BLOCKING"));
    gate.set();
    expect_unanswered(&chat.placed(background_task.id).await, "stale").await;
    chat.harness.close(ctx()).await.unwrap();
}

// ─── Overflow compaction ──────────────────────────────────────────────────

fn enabled() -> pi_durable::harness::PartialCompactionPolicy {
    policy(true, 1000, 150, 0)
}

#[tokio::test]
async fn compacts_and_retries_with_the_same_attempt_leaving_the_error_out_of_the_retry() {
    let chat = fresh().await;
    chat.history().await;
    chat.compaction(enabled());
    chat.faux.summary_msg(answer("SUMMARY"));
    let attempt = Arc::new(parking_lot::Mutex::new(None));
    chat.faux.agent_msg(failure(OVERFLOW));
    {
        let (harness, root, attempt) = (chat.harness.clone(), chat.root.clone(), attempt.clone());
        chat.faux.agent(step(move |_| async move {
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
            *attempt.lock() = live.generation.map(|generation| generation.attempt);
            answer("fits")
        }));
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
    assert_eq!(*attempt.lock(), Some(1));
    let kinds = chat.kinds().await;
    assert_eq!(
        kinds[kinds.len() - 5..],
        [
            "pi.user",
            "pi.assistant",
            "pi.compaction",
            "pi.system",
            "pi.assistant"
        ]
    );
    let compaction = all_entries(&chat.root)
        .await
        .into_iter()
        .find(|record| record.kind == "pi.compaction")
        .unwrap();
    assert_eq!(compaction.data, Some(json!({"reason": "overflow"})));
    let retry = chat.faux.agent_requests().last().unwrap().messages.clone();
    assert_eq!(retry[0]["role"], "system");
    assert!(user_text(&retry[1]).contains("SUMMARY"));
    assert!(!retry
        .iter()
        .any(|message| message["role"] == "assistant" && message["stopReason"] == "error"));
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_a_second_overflow_with_its_error_entry() {
    let chat = fresh().await;
    chat.history().await;
    chat.compaction(enabled());
    chat.faux.summary_msg(answer("SUMMARY"));
    chat.faux.agent_msg(failure(OVERFLOW));
    chat.faux.agent_msg(failure(OVERFLOW));
    let input = chat
        .root
        .submit(SubmissionDraft::input(text("u4", 100)), ctx())
        .await
        .unwrap();
    let settled = input.wait(ctx()).await.unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref(), settled.detail),
        (
            SubmissionStatus::Unanswered,
            Some("model_error"),
            Some(json!(OVERFLOW))
        )
    );
    let kinds = chat.kinds().await;
    assert_eq!(
        kinds.iter().filter(|kind| *kind == "pi.compaction").count(),
        1
    );
    assert_eq!(kinds.last().unwrap(), "pi.assistant");
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_without_compacting_when_compaction_is_disabled_even_for_a_retryable_looking_overflow(
) {
    let chat = fresh().await;
    chat.history().await;
    chat.faux
        .agent_msg(failure(&format!("overloaded: {OVERFLOW}")));
    let input = chat
        .root
        .submit(SubmissionDraft::input(text("u4", 100)), ctx())
        .await
        .unwrap();
    let settled = input.wait(ctx()).await.unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("model_error"))
    );
    assert_eq!(chat.faux.agent_requests().len(), 4);
    assert_eq!(chat.faux.summary_requests().len(), 0);
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_after_a_blocking_threshold_compaction_in_the_same_generation() {
    let chat = fresh_window(1000).await;
    chat.history().await;
    chat.compaction(blocking());
    chat.faux.summary_msg(answer("SUMMARY"));
    chat.faux.agent_msg(failure(OVERFLOW));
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
    assert_eq!(chat.faux.summary_requests().len(), 1);
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_with_the_overflow_text_when_compaction_declines_fails_or_cannot_cut() {
    for (name, requests) in [("declines", 0), ("fails", 1), ("cannot cut", 0)] {
        let chat = fresh().await;
        chat.turn(&text("u1", 100), &text("a1", 100)).await;
        chat.compaction(enabled());
        match name {
            "declines" => decline_hook(&chat.registry),
            "fails" => chat.faux.summary_msg(failure("bad request")),
            // Classification finds no cut, so no compaction starts and the ordinary failure carries the text.
            _ => chat.compaction(policy(true, 1000, 100_000, 0)),
        }
        chat.faux.agent_msg(failure(OVERFLOW));
        let input = chat
            .root
            .submit(SubmissionDraft::input(text("u4", 100)), ctx())
            .await
            .unwrap();
        let settled = input.wait(ctx()).await.unwrap();
        assert_eq!(
            (settled.status, settled.reason.as_deref(), settled.detail),
            (
                SubmissionStatus::Unanswered,
                Some("model_error"),
                Some(json!(OVERFLOW))
            ),
            "{name}"
        );
        assert_eq!(chat.faux.summary_requests().len(), requests, "{name}");
        chat.harness.close(ctx()).await.unwrap();
    }
}

// ─── Estimates and interactions ───────────────────────────────────────────

#[tokio::test]
async fn ignores_usage_measured_before_a_summary_placed_mid_run() {
    for clock in ["real", "fixed"] {
        let mut options = OpenOptions::with_window(2000);
        if clock == "fixed" {
            options.fixed_clock = Some(1_000);
        }
        let chat = fresh_with(options).await;
        let (tool_gate, tool_reached) = (Latch::new(), Latch::new());
        {
            let (tool_gate, tool_reached) = (tool_gate.clone(), tool_reached.clone());
            add_tool(
                &chat.registry,
                tool("slow", move |_, _, _| {
                    let (tool_gate, tool_reached) = (tool_gate.clone(), tool_reached.clone());
                    async move {
                        tool_reached.set();
                        tool_gate.wait().await;
                        Ok(ToolExecutionResult::text(text("result", 200)))
                    }
                }),
            );
        }
        chat.root
            .configure(tools_named(&["slow"]), ctx())
            .await
            .unwrap();
        chat.turn(&text("u1", 220), &text("a1", 220)).await;
        chat.turn(&text("u2", 220), &text("a2", 220)).await;
        chat.turn(&text("u3", 220), &text("a3", 220)).await;
        // Background at 900, blocking at 1500: the tool call's usage plus its result would cross 1500.
        chat.compaction(policy(true, 500, 150, 600));
        // The request starts a background compaction; its tool call's usage measures the whole context.
        chat.faux
            .agent_msg(assistant_calls("", &[("c1", "slow", json!({}))]));
        chat.faux.agent_msg(answer("done"));
        let (summary_gate, summary_reached) = (Latch::new(), Latch::new());
        chat.faux.summary(gated(
            &summary_gate,
            answer("SUMMARY"),
            Some(&summary_reached),
        ));
        let input = chat
            .root
            .submit(SubmissionDraft::input(text("u4", 50)), ctx())
            .await
            .unwrap();
        tool_reached.wait().await;
        summary_reached.wait().await;
        let background_task = chat.compaction_tasks().await.remove(0);
        summary_gate.set();
        // Queued: the run is busy in its tool round.
        let queued = chat.placed(background_task.id).await;
        assert_eq!(
            queued.status(ctx()).await.unwrap().status,
            SubmissionStatus::Queued,
            "{clock}"
        );
        tool_gate.set();
        assert_eq!(
            input.wait(ctx()).await.unwrap().status,
            SubmissionStatus::Done,
            "{clock}"
        );
        // The summary landed at postTools; the successor saw a small context and did not compact again.
        assert_eq!(chat.faux.summary_requests().len(), 1, "{clock}");
        assert!(chat.compaction_tasks().await.is_empty(), "{clock}");
        assert!(
            first_user_text(&chat.faux.agent_requests().last().unwrap().messages)
                .contains("SUMMARY"),
            "{clock}"
        );
        chat.harness.close(ctx()).await.unwrap();
    }
}

#[tokio::test]
async fn rebaselines_the_system_prompt_over_kept_system_deltas() {
    let chat = fresh().await;
    let mood = Arc::new(parking_lot::Mutex::new("cheerful".to_owned()));
    {
        let mood = mood.clone();
        add_section(&chat.registry, "mood", false, move || {
            let value = mood.lock().clone();
            async move { value }
        });
    }
    chat.turn(&text("u1", 100), &text("a1", 100)).await;
    chat.turn(&text("u2", 100), &text("a2", 100)).await;
    *mood.lock() = "terse".into();
    chat.turn(&text("u3", 100), &text("a3", 100)).await;
    chat.compaction(policy(false, 1000, 250, 0));
    chat.faux.summary_msg(answer("SUMMARY"));
    let id = chat.compact().await;
    chat.outcome(id).await;
    // The kept range holds the delta for the terse mood; the next request has one complete baseline.
    assert!(chat
        .root
        .context(ctx(), None)
        .await
        .unwrap()
        .entries
        .iter()
        .any(|record| record.kind == "pi.system"));
    chat.turn("next", "ok").await;
    let request = chat.faux.agent_requests().last().unwrap().messages.clone();
    let systems: Vec<&Value> = request
        .iter()
        .filter(|message| message["role"] == "system")
        .collect();
    assert_eq!(systems.len(), 1);
    assert_eq!(
        systems[0]["sections"],
        json!({"preamble": "You are helpful.", "mood": "terse"})
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn places_an_older_queued_summary_and_the_current_one_together_when_idle_admission_drains_the_inbox(
) {
    let chat = fresh().await;
    chat.history().await;
    let (gate, reached) = (Latch::new(), Latch::new());
    chat.faux
        .agent(gated(&gate, failure("bad request"), Some(&reached)));
    let failed = chat
        .root
        .submit(SubmissionDraft::input("fails"), ctx())
        .await
        .unwrap();
    reached.wait().await;
    chat.faux.summary_msg(answer("OLDER"));
    let older_id = chat.compact().await;
    let older = chat.placed(older_id).await;
    gate.set();
    failed.wait(ctx()).await.unwrap();
    // Idle now, with the older summary still queued; the current one queues behind it and a final boundary runs.
    chat.faux.summary_msg(answer("CURRENT"));
    let current_id = chat.compact().await;
    let current = chat.placed(current_id).await;
    assert_eq!(
        older.status(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    assert_eq!(
        current.status(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    assert!(first_user_text(&chat.messages().await).contains("CURRENT"));
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn places_a_hooks_summary_and_holds_while_work_the_hook_created_runs() {
    let chat = fresh().await;
    let child_gate = Latch::new();
    let child = {
        let gate = child_gate.clone();
        define_task(
            "test.child",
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
        .phase("run", move |_task, runtime, context| {
            let gate = gate.clone();
            async move {
                gate.wait().await;
                runtime
                    .commit(
                        |_, _| async { Ok(Some(NextTaskState::completed(&Value::Null)?)) },
                        &context,
                    )
                    .await
            }
        })
        .build()
    };
    install(
        &chat.registry,
        pi_durable::harness::Extension::new("child").with_task(child.clone()),
    );
    {
        let (harness, root, child) = (chat.harness.clone(), chat.root.id, child.clone());
        add_compaction_hook(
            &chat.registry,
            compaction_hook_with_context(move |_, api, hook_context| {
                let (harness, child) = (harness.clone(), child.clone());
                async move {
                    harness
                        .commit(
                            move |tx| async move {
                                let mut options =
                                    TaskOptions::new(TaskOwnership::Task(api.task_id));
                                options.conversation_id = Some(root);
                                tx.create_task(&child, json!({}), options).await
                            },
                            &hook_context,
                        )
                        .await?;
                    Ok(Some(CompactionDecision::Summary("HOOK".into())))
                }
            }),
        );
    }
    chat.history().await;
    let id = chat.compact().await;
    let harness = chat.harness.clone();
    wait_for(|| {
        let harness = harness.clone();
        async move {
            harness
                .get_task(id, ctx())
                .await
                .unwrap()
                .unwrap()
                .state
                .status()
                == TaskStatus::Completing
        }
    })
    .await;
    // The summary and the status removal landed at the hold.
    assert_eq!(chat.kinds().await.last().unwrap(), "pi.compaction");
    assert!(chat.live().await.compactions.is_none());
    child_gate.set();
    assert!(matches!(
        chat.outcome(id).await,
        TaskOutcome::Completed { .. }
    ));
    chat.harness.close(ctx()).await.unwrap();
}
