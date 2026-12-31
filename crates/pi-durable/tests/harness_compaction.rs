//! Port of `test/harness-compaction.test.ts`, part 1: range selection, serialization, manual compaction and
//! compaction outcomes. Parts 2 and 3 are `harness_compaction_auto` and `harness_compaction_more`.
//!
//! Dropped TS cases (all three files):
//! - "removes the status of a faulted compaction": it makes `Models.getModel` throw; `HarnessModels::get_model`
//!   returns an `Option` and cannot fail in Rust.
//! Changed in the port: SQLite reopen cases use `MemoryStorage::reopen` (`harness_compaction_more`); the blocking
//! compaction fault case makes the faux `stream` return `Err` instead of swapping `completeSimple`; the "blocked
//! compaction" case stores a hand-built `pi.compaction` task at version 2; the silent-overflow case cannot use a
//! negative `reserveTokens` (unsigned policy) and uses `keepRecentTokens: 100_000` instead.

mod harness_compaction_support;
mod harness_more_support;
mod harness_support;

use std::sync::atomic::{AtomicU64, Ordering};

use harness_compaction_support::*;
use harness_more_support::{add_tool, noop_tool, tool, Latch};
use harness_support::*;
use pi_durable::harness::compaction::{select_cut, serialize_conversation};
use pi_durable::harness::context::order_tool_results;
use pi_durable::harness::live::{live_doc, LiveState};
use pi_durable::harness::provider::{provider_doc, ProviderState};
use pi_durable::harness::{CompactionDecision, ContextView, SubmissionDraft, ToolExecutionResult};
use pi_durable::ids::EntryId;
use pi_durable::types::{
    ContextEdit, ContextEditAction, EntryDraft, EntryRecord, SubmissionStatus, TaskOutcome,
    TaskState,
};
use serde_json::{json, Value};

// ─── Range selection ──────────────────────────────────────────────────────

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn entry(kind: &str, model: Vec<Value>, head: Option<u64>) -> EntryRecord {
    EntryRecord {
        id: EntryId(NEXT_ID.fetch_add(1, Ordering::SeqCst)),
        conversation_id: 1.into(),
        kind: kind.to_owned(),
        model: Some(model),
        data: None,
        head: head.map(EntryId),
        edits: None,
        by_task_id: None,
    }
}

fn user(content: &str) -> Value {
    json!({"role": "user", "content": content, "timestamp": 0})
}

fn asst(content: &str, calls: &[&str], stop: &str) -> Value {
    let mut blocks = vec![json!({"type": "text", "text": content})];
    for id in calls {
        blocks.push(json!({"type": "toolCall", "id": id, "name": "read", "arguments": {}}));
    }
    let mut message = assistant_with(content, &[], stop);
    message["content"] = Value::Array(blocks);
    message
}

fn tool_result(call_id: &str, content: &str) -> Value {
    json!({
        "role": "toolResult", "toolCallId": call_id, "toolName": "read",
        "content": [{"type": "text", "text": content}], "isError": false, "timestamp": 0
    })
}

/// A view over `entries` whose contributions are their models, with excluded assistants removed.
fn view(entries: Vec<EntryRecord>, head: Option<EntryRecord>) -> ContextView {
    let all: Vec<EntryRecord> = head.iter().cloned().chain(entries).collect();
    let contributions: Vec<Vec<Value>> = all
        .iter()
        .map(|record| {
            record
                .model
                .clone()
                .unwrap_or_default()
                .into_iter()
                .filter(|message| {
                    message["role"] != "assistant"
                        || !["error", "aborted", "deferred"]
                            .contains(&message["stopReason"].as_str().unwrap_or(""))
                })
                .collect()
        })
        .collect();
    let flat: Vec<Value> = contributions.iter().flatten().cloned().collect();
    ContextView {
        head,
        entries: all,
        contributions,
        messages: order_tool_results(&flat),
    }
}

fn plain(content: &str) -> Value {
    asst(content, &[], "stop")
}

#[test]
fn keeps_about_keep_recent_tokens_and_cuts_at_the_first_candidate_at_or_after_the_budget() {
    let entries = vec![
        entry("pi.user", vec![user(&text("1", 10))], None),
        entry("pi.assistant", vec![asst("2", &["c1"], "stop")], None),
        entry(
            "pi.tool-result",
            vec![tool_result("c1", &text("3", 3000))],
            None,
        ),
        entry("pi.assistant", vec![plain(&text("4", 10))], None),
        entry("pi.user", vec![user(&text("5", 10))], None),
        entry("pi.assistant", vec![plain(&text("6", 10))], None),
    ];
    assert_eq!(select_cut(&view(entries, None), 2000), Some(3));
}

#[test]
fn cuts_at_a_user_entry() {
    let entries = vec![
        entry("pi.user", vec![user(&text("u1", 100))], None),
        entry("pi.assistant", vec![plain(&text("a1", 100))], None),
        entry("pi.user", vec![user(&text("u2", 100))], None),
        entry("pi.assistant", vec![plain(&text("a2", 100))], None),
    ];
    assert_eq!(select_cut(&view(entries, None), 150), Some(2));
}

#[test]
fn cuts_at_an_assistant_in_the_middle_of_one_long_run_and_never_at_a_tool_result() {
    let mut entries = vec![entry("pi.user", vec![user("do it")], None)];
    for index in 0..5 {
        entries.push(entry(
            "pi.assistant",
            vec![asst(
                &format!("step {index}"),
                &[&format!("c{index}")],
                "stop",
            )],
            None,
        ));
        entries.push(entry(
            "pi.tool-result",
            vec![tool_result(
                &format!("c{index}"),
                &text(&format!("r{index}"), 100),
            )],
            None,
        ));
    }
    let kinds: Vec<String> = entries.iter().map(|record| record.kind.clone()).collect();
    let cut = select_cut(&view(entries, None), 150).unwrap();
    // The budget is reached at the fourth result; the cut is the last call, whose result it keeps.
    assert_eq!(kinds[cut], "pi.assistant");
    assert_eq!(cut, 9);
}

// Regression coverage for #10407.
#[test]
fn never_cuts_at_a_display_only_entry_where_the_budget_is_reached() {
    let entries = vec![
        entry("pi.user", vec![user(&text("u1", 100))], None),
        entry("pi.assistant", vec![plain(&text("a1", 100))], None),
        entry("chat.message", vec![], None),
        entry("pi.assistant", vec![plain(&text("a2", 100))], None),
    ];
    // The budget is reached at a1; the display-only entry after it is skipped for the assistant a2.
    assert_eq!(select_cut(&view(entries.clone(), None), 150), Some(1));
    assert_eq!(select_cut(&view(entries, None), 50), Some(3));
}

#[test]
fn keeps_a_huge_last_tool_result_together_with_its_assistant() {
    let entries = vec![
        entry("pi.user", vec![user("u")], None),
        entry("pi.assistant", vec![asst("a", &["c"], "stop")], None),
        entry(
            "pi.tool-result",
            vec![tool_result("c", &text("big", 5000))],
            None,
        ),
    ];
    assert_eq!(select_cut(&view(entries, None), 100), Some(1));
}

#[test]
fn never_cuts_at_a_system_entry_or_an_excluded_error_or_aborted_answer() {
    let entries = vec![
        entry("pi.user", vec![user(&text("u1", 100))], None),
        entry("pi.assistant", vec![plain(&text("a1", 100))], None),
        entry(
            "pi.system",
            vec![
                json!({"role": "system", "content": "", "sections": {"s": text("s", 100)}, "timestamp": 0}),
            ],
            None,
        ),
        entry(
            "pi.assistant",
            vec![asst(&text("err", 100), &[], "error")],
            None,
        ),
        entry(
            "pi.assistant",
            vec![asst(&text("stopped", 100), &[], "aborted")],
            None,
        ),
        entry("pi.assistant", vec![plain(&text("a2", 100))], None),
    ];
    // The walk reaches 150 at the system entry; the excluded answers after it contribute nothing.
    assert_eq!(select_cut(&view(entries, None), 150), Some(5));
}

#[test]
fn follows_edited_contributions_an_omitted_entry_adds_nothing_and_is_no_candidate() {
    let entries = vec![
        entry("pi.user", vec![user(&text("u1", 100))], None),
        entry("pi.assistant", vec![plain(&text("a1", 100))], None),
        entry("pi.user", vec![user(&text("u2", 100))], None),
        entry("pi.assistant", vec![plain(&text("a2", 100))], None),
    ];
    let plain_view = view(entries, None);
    assert_eq!(select_cut(&plain_view, 150), Some(2));
    let contributions: Vec<Vec<Value>> = plain_view
        .contributions
        .iter()
        .enumerate()
        .map(|(index, messages)| if index == 2 { vec![] } else { messages.clone() })
        .collect();
    let flat: Vec<Value> = contributions.iter().flatten().cloned().collect();
    let omitted = ContextView {
        messages: order_tool_results(&flat),
        contributions,
        ..plain_view
    };
    assert_eq!(select_cut(&omitted, 150), Some(1));
}

#[test]
fn does_not_cut_at_a_user_entry_that_a_result_of_the_preceding_call_still_follows() {
    let entries = vec![
        entry("pi.user", vec![user(&text("u1", 100))], None),
        entry("pi.assistant", vec![asst("a", &["c"], "stop")], None),
        entry("pi.user", vec![user(&text("steer", 100))], None),
        entry(
            "pi.tool-result",
            vec![tool_result("c", &text("r", 100))],
            None,
        ),
        entry("pi.assistant", vec![plain(&text("a2", 100))], None),
    ];
    // The budget is reached at the steer; its result follows it, so the cut moves to the next assistant.
    assert_eq!(select_cut(&view(entries, None), 250), Some(4));
}

#[test]
fn finds_nothing_when_the_budget_is_never_reached_or_only_the_marker_precedes_the_cut() {
    let small = vec![
        entry("pi.user", vec![user("hi")], None),
        entry("pi.assistant", vec![plain("hello")], None),
    ];
    assert_eq!(select_cut(&view(small, None), 150), None);
    let marker = entry("pi.compaction", vec![user("summary")], Some(0));
    // The budget is reached at the only entry after the marker, so the marker alone would be summarized.
    assert_eq!(
        select_cut(
            &view(
                vec![entry("pi.user", vec![user(&text("u", 200))], None)],
                Some(marker)
            ),
            150
        ),
        None
    );
}

#[test]
fn summarizes_an_earlier_summary_marker_first() {
    let marker = entry("pi.compaction", vec![user("EARLIER")], Some(0));
    let kept = vec![
        entry("pi.user", vec![user(&text("u1", 100))], None),
        entry("pi.assistant", vec![plain(&text("a1", 100))], None),
        entry("pi.user", vec![user(&text("u2", 100))], None),
        entry("pi.assistant", vec![plain(&text("a2", 100))], None),
    ];
    let selected = view(kept, Some(marker));
    assert_eq!(select_cut(&selected, 150), Some(3));
    let source: Vec<Value> = selected.contributions[..3]
        .iter()
        .flatten()
        .cloned()
        .collect();
    assert!(serialize_conversation(&source).starts_with("[User]: EARLIER"));
}

// ─── Serialization ────────────────────────────────────────────────────────

#[test]
fn writes_a_transcript_truncates_tool_results_and_omits_system_messages_and_thinking() {
    let mut assistant_message = assistant_with("", &[], "stop");
    assistant_message["content"] = json!([
        {"type": "thinking", "thinking": "hmm"},
        {"type": "text", "text": "sure"},
        {"type": "toolCall", "id": "c", "name": "read", "arguments": {"path": "a.ts"}}
    ]);
    let messages = vec![
        json!({"role": "system", "content": "", "sections": {"s": "hidden"}, "timestamp": 0}),
        user("hello"),
        assistant_message,
        tool_result("c", &"y".repeat(2500)),
    ];
    let serialized = serialize_conversation(&messages);
    assert!(!serialized.contains("hidden"));
    assert!(serialized.contains("[User]: hello"));
    assert!(!serialized.contains("hmm"));
    assert!(!serialized.contains("[Assistant thinking]"));
    assert!(serialized.contains("[Assistant]: sure"));
    assert!(serialized.contains("[Assistant tool calls]: read(path=\"a.ts\")"));
    assert!(serialized.contains(&format!(
        "[Tool result]: {}\n\n[... 500 more characters truncated]",
        "y".repeat(2000)
    )));
}

// ─── Manual compaction ────────────────────────────────────────────────────

#[tokio::test]
async fn places_the_summary_at_once_when_idle_and_keeps_raw_history() {
    let chat = fresh().await;
    chat.history().await;
    let before = all_entries(&chat.root).await;
    let usage_before = chat.usage_input().await;
    chat.faux.summary_msg(answer("SUMMARY"));

    let id = chat
        .root
        .compact(Some("focus on files".into()), ctx())
        .await
        .unwrap();
    let placed = chat.placed(id).await.wait(ctx()).await.unwrap();
    assert_eq!(placed.status, SubmissionStatus::Done);

    // Raw history is unchanged; one summary entry heads the first kept entry, u3.
    let after = all_entries(&chat.root).await;
    assert_eq!(after[..before.len()], before[..]);
    let marker = after.last().unwrap();
    let u3 = before
        .iter()
        .find(|record| entry_user_text(record).starts_with("u3"))
        .unwrap();
    assert_eq!(marker.kind, "pi.compaction");
    assert_eq!(marker.head, Some(u3.id));
    assert_eq!(marker.data, Some(json!({"reason": "manual"})));
    assert_eq!(placed.entry, Some(marker.id));
    assert_eq!(
        entry_user_text(marker),
        "The conversation history before this point was compacted into the following summary:\n\n<summary>\nSUMMARY\n</summary>"
    );

    // The model context is the summary followed by the kept entries.
    let messages = chat.messages().await;
    assert_eq!(
        messages.iter().map(user_text).collect::<Vec<_>>(),
        [entry_user_text(marker), text("u3", 100), text("a3", 100)]
    );

    // The summarizer saw the serialized prefix, the prompt, and the instructions, without tools or caching.
    let request = &chat.faux.summary_requests()[0];
    assert_eq!(request.messages.len(), 2);
    let prompt = user_text(&request.messages[1]);
    assert!(
        prompt.starts_with("<conversation>\n[User]: u1 "),
        "{prompt}"
    );
    assert!(prompt.contains("[Assistant]: a2 "));
    assert!(!prompt.contains("u3 "));
    assert!(prompt.contains("## Goal"));
    assert!(prompt.ends_with("\n\nAdditional focus: focus on files"));
    let provider = chat
        .harness
        .session()
        .snapshot_as::<ProviderState>(provider_doc(), chat.root.id, ctx())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(request.options.extra["cacheRetention"], "none");
    assert_eq!(request.options.max_tokens, Some(800));
    assert_eq!(request.options.session_id, Some(provider.session_id));
    assert!(request.options.extra.get("deferred").is_none());

    // The summarizer's spend is in the ledger, and nothing counts it again later.
    assert!(chat.usage_input().await > usage_before);
    chat.turn("next", "done").await;
    let agent = chat.faux.agent_requests().last().unwrap().messages.clone();
    // The next request: one complete system baseline leading the summary, the kept turn, and the new input (#10904).
    assert_eq!(
        roles(&agent),
        ["system", "user", "user", "assistant", "user"]
    );
    assert_eq!(agent[0]["sections"]["preamble"], "You are helpful.");
    chat.harness.close(ctx()).await.unwrap();
}

// Regression coverage for #10424.
#[tokio::test]
async fn creates_provider_state_before_a_legacy_conversations_summarization_request() {
    let chat = fresh().await;
    chat.history().await;
    let id = chat.root.id;
    chat.root
        .commit(
            move |tx| async move { tx.retire_doc(provider_doc(), id).await },
            ctx(),
        )
        .await
        .unwrap();
    assert!(chat
        .harness
        .session()
        .snapshot_as::<ProviderState>(provider_doc(), id, ctx())
        .await
        .unwrap()
        .is_none());
    chat.faux.summary_msg(answer("SUMMARY"));
    let task = chat.compact().await;
    assert!(matches!(
        chat.outcome(task).await,
        TaskOutcome::Completed { .. }
    ));
    let stored = chat
        .harness
        .session()
        .snapshot_as::<ProviderState>(provider_doc(), id, ctx())
        .await
        .unwrap()
        .unwrap();
    // A UUID version 7.
    let parts: Vec<&str> = stored.session_id.split('-').collect();
    assert_eq!(
        parts.iter().map(|part| part.len()).collect::<Vec<_>>(),
        [8, 4, 4, 4, 12]
    );
    assert!(parts[2].starts_with('7'));
    assert_eq!(
        chat.faux.summary_requests()[0].options.session_id,
        Some(stored.session_id)
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn keeps_working_while_busy_and_places_the_summary_at_the_next_final_boundary() {
    let chat = fresh().await;
    chat.history().await;
    let (gate, reached) = (Latch::new(), Latch::new());
    chat.faux
        .agent(gated(&gate, answer("late answer"), Some(&reached)));
    let input = chat
        .root
        .submit(SubmissionDraft::input("busy"), ctx())
        .await
        .unwrap();
    reached.wait().await;
    chat.faux.summary_msg(answer("SUMMARY"));
    let id = chat.compact().await;
    let submission = chat.placed(id).await;
    assert_eq!(
        submission.status(ctx()).await.unwrap().status,
        SubmissionStatus::Queued
    );
    gate.set();
    assert_eq!(
        input.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    assert_eq!(
        submission.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    // The summary follows the answer; the kept range still includes the busy turn.
    let kinds = chat.kinds().await;
    assert_eq!(
        kinds[kinds.len() - 3..],
        ["pi.user", "pi.assistant", "pi.compaction"]
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn places_a_queued_summary_at_post_tools_and_the_run_continues_in_the_compacted_context() {
    let chat = fresh().await;
    add_tool(
        &chat.registry,
        tool("wait", |_, _, _| async {
            Ok(ToolExecutionResult::text("waited"))
        }),
    );
    chat.root
        .configure(tools_named(&["wait"]), ctx())
        .await
        .unwrap();
    chat.history().await;
    let (gate, reached) = (Latch::new(), Latch::new());
    chat.faux.agent(gated(
        &gate,
        assistant_calls("", &[("c1", "wait", json!({}))]),
        Some(&reached),
    ));
    chat.faux.agent_msg(answer("after tools"));
    let input = chat
        .root
        .submit(SubmissionDraft::input("use a tool"), ctx())
        .await
        .unwrap();
    reached.wait().await;
    chat.faux.summary_msg(answer("SUMMARY"));
    let id = chat.compact().await;
    chat.outcome(id).await;
    gate.set();
    assert_eq!(
        input.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    // The continuation request starts with the new baseline, then the summary, ahead of the kept tool call (#10904).
    let continuation = chat.faux.agent_requests().last().unwrap().messages.clone();
    assert_eq!(continuation[0]["role"], "system");
    assert!(user_text(&continuation[1]).contains("<summary>\nSUMMARY\n</summary>"));
    let kinds = chat.kinds().await;
    assert_eq!(
        kinds[kinds.len() - 4..],
        [
            "pi.tool-result",
            "pi.compaction",
            "pi.system",
            "pi.assistant"
        ]
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn runs_follow_ups_left_by_a_failed_run_after_placing_the_summary() {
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
    let follow_up = chat
        .root
        .submit(SubmissionDraft::input("follow-up"), ctx())
        .await
        .unwrap();
    gate.set();
    assert_eq!(
        failed.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Unanswered
    );
    assert_eq!(
        follow_up.status(ctx()).await.unwrap().status,
        SubmissionStatus::Queued
    );

    chat.faux.summary_msg(answer("SUMMARY"));
    chat.faux.agent_msg(answer("followed"));
    let id = chat.compact().await;
    chat.outcome(id).await;
    assert_eq!(
        follow_up.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    let request = chat.faux.agent_requests().last().unwrap().messages.clone();
    assert!(first_user_text(&request).contains("SUMMARY"));
    assert!(request
        .iter()
        .any(|message| user_text(message) == "follow-up"));
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn settles_stale_when_a_reset_lands_while_it_summarizes() {
    let chat = fresh().await;
    chat.history().await;
    let (gate, reached) = (Latch::new(), Latch::new());
    chat.faux
        .summary(gated(&gate, answer("SUMMARY"), Some(&reached)));
    let id = chat.compact().await;
    reached.wait().await;
    chat.root.reset(None, ctx()).await.unwrap();
    gate.set();
    let submission = chat.placed(id).await.status(ctx()).await.unwrap();
    assert_eq!(submission.status, SubmissionStatus::Unanswered);
    assert_eq!(submission.reason.as_deref(), Some("stale"));
    assert_eq!(chat.kinds().await.last().unwrap(), "pi.reset");
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn does_not_make_the_conversation_busy_a_submission_during_summarization_starts_its_run_at_once(
) {
    let chat = fresh().await;
    chat.history().await;
    let (summary_gate, summary_reached) = (Latch::new(), Latch::new());
    chat.faux.summary(gated(
        &summary_gate,
        answer("SUMMARY"),
        Some(&summary_reached),
    ));
    let id = chat.compact().await;
    summary_reached.wait().await;
    let (answer_gate, answer_reached) = (Latch::new(), Latch::new());
    chat.faux
        .agent(gated(&answer_gate, answer("a4"), Some(&answer_reached)));
    let input = chat
        .root
        .submit(SubmissionDraft::input("u4"), ctx())
        .await
        .unwrap();
    // Placed and answered immediately with the uncompacted context, not queued behind the compaction.
    assert_eq!(
        input.status(ctx()).await.unwrap().status,
        SubmissionStatus::Placed
    );
    answer_reached.wait().await;
    assert_eq!(
        first_user_text(&chat.faux.agent_requests().last().unwrap().messages),
        text("u1", 100)
    );
    // The summary is ready while the run is busy, so it queues and lands after the answer.
    summary_gate.set();
    let submission = chat.placed(id).await;
    assert_eq!(
        submission.status(ctx()).await.unwrap().status,
        SubmissionStatus::Queued
    );
    answer_gate.set();
    assert_eq!(
        input.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    assert_eq!(
        submission.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    let kinds = chat.kinds().await;
    assert_eq!(
        kinds[kinds.len() - 3..],
        ["pi.user", "pi.assistant", "pi.compaction"]
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn counts_the_spend_of_a_summary_that_ends_stale_and_writes_no_entry_for_it() {
    let chat = fresh().await;
    chat.history().await;
    let before = chat.usage_input().await;
    let (gate, reached) = (Latch::new(), Latch::new());
    chat.faux
        .summary(gated(&gate, answer("SUMMARY"), Some(&reached)));
    let id = chat.compact().await;
    reached.wait().await;
    chat.root.reset(None, ctx()).await.unwrap();
    gate.set();
    let submission = chat.placed(id).await.status(ctx()).await.unwrap();
    assert_eq!(
        (submission.status, submission.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("stale"))
    );
    assert!(chat.usage_input().await > before);
    assert!(!chat.kinds().await.contains(&"pi.compaction".to_owned()));
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn lets_the_compaction_that_cuts_furthest_win_whatever_finishes_first() {
    let chat = fresh().await;
    chat.history().await;
    let (first, first_reached) = (Latch::new(), Latch::new());
    chat.faux
        .summary(gated(&first, answer("FIRST"), Some(&first_reached)));
    let early = chat.compact().await;
    first_reached.wait().await;
    chat.turn(&text("u4", 100), &text("a4", 100)).await;
    chat.faux.summary_msg(answer("SECOND"));
    let later = chat.compact().await;
    assert!(matches!(
        chat.outcome(later).await,
        TaskOutcome::Completed { .. }
    ));
    first.set();
    // The early compaction cut at u3, before the later cut at u4.
    let submission = chat.placed(early).await.status(ctx()).await.unwrap();
    assert_eq!(
        (submission.status, submission.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("stale"))
    );
    assert!(first_user_text(&chat.messages().await).contains("SECOND"));
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn places_an_older_selected_summary_that_cuts_later_than_the_newer_one() {
    let chat = fresh().await;
    chat.history().await;
    // A: small budget, late cut; selected first, finishes last.
    let (gate, reached) = (Latch::new(), Latch::new());
    chat.faux.summary(gated(&gate, answer("A"), Some(&reached)));
    let a = chat.compact().await;
    reached.wait().await;
    // B: larger budget, earlier cut; placed first.
    chat.compaction(policy(false, 1000, 350, 0));
    chat.faux.summary_msg(answer("B"));
    let b = chat.compact().await;
    chat.outcome(b).await;
    assert!(first_user_text(&chat.messages().await).contains('B'));
    gate.set();
    let submission = chat.placed(a).await.status(ctx()).await.unwrap();
    assert_eq!(submission.status, SubmissionStatus::Done);
    let messages = chat.messages().await;
    assert!(first_user_text(&messages).contains("<summary>\nA\n</summary>"));
    assert_eq!(
        messages[1..].iter().map(user_text).collect::<Vec<_>>(),
        [text("u3", 100), text("a3", 100)]
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn places_two_queued_summaries_in_one_boundary_when_the_second_cuts_before_at_or_after_the_first(
) {
    for (order, keeps, stale) in [
        ("before", [150u64, 350], true),
        ("at", [150, 150], false),
        ("after", [350, 150], false),
    ] {
        let chat = fresh().await;
        chat.history().await;
        let (gate, reached) = (Latch::new(), Latch::new());
        chat.faux
            .agent(gated(&gate, answer("done"), Some(&reached)));
        let input = chat
            .root
            .submit(SubmissionDraft::input("busy"), ctx())
            .await
            .unwrap();
        reached.wait().await;
        let mut submissions = Vec::new();
        for (index, keep) in keeps.iter().enumerate() {
            chat.compaction(policy(false, 1000, *keep, 0));
            chat.faux.summary_msg(answer(&format!("S{index}")));
            let id = chat.compact().await;
            submissions.push(chat.placed(id).await);
        }
        gate.set();
        input.wait(ctx()).await.unwrap();
        let mut statuses = Vec::new();
        for submission in &submissions {
            statuses.push(submission.wait(ctx()).await.unwrap().status);
        }
        let second = if stale {
            SubmissionStatus::Unanswered
        } else {
            SubmissionStatus::Done
        };
        assert_eq!(
            statuses,
            [SubmissionStatus::Done, second],
            "second cuts {order} the first"
        );
        chat.harness.close(ctx()).await.unwrap();
    }
}

#[tokio::test]
async fn is_aborted_by_conversation_abort_an_already_queued_summary_survives_it() {
    let chat = fresh().await;
    chat.history().await;
    let reached = Latch::new();
    chat.faux
        .summary(gated(&Latch::new(), answer("SUMMARY"), Some(&reached)));
    let id = chat.compact().await;
    reached.wait().await;
    assert_eq!(chat.live().await.compactions.unwrap().len(), 1);
    chat.root.abort(ctx(), Default::default()).await.unwrap();
    assert!(matches!(
        chat.outcome(id).await,
        TaskOutcome::Aborted { .. }
    ));
    assert!(chat.live().await.compactions.is_none());
    assert!(!chat.kinds().await.contains(&"pi.compaction".to_owned()));

    // Queued while busy, then Esc: the queued write stays and lands with the next run's boundary.
    let (gate, busy) = (Latch::new(), Latch::new());
    chat.faux.agent(gated(&gate, answer("never"), Some(&busy)));
    chat.root
        .submit(SubmissionDraft::input("busy"), ctx())
        .await
        .unwrap();
    busy.wait().await;
    chat.faux.summary_msg(answer("SUMMARY"));
    let queued = chat.compact().await;
    let submission = chat.placed(queued).await;
    chat.root.abort(ctx(), Default::default()).await.unwrap();
    assert_eq!(
        submission.status(ctx()).await.unwrap().status,
        SubmissionStatus::Queued
    );
    assert_eq!(
        submission.abort(ctx()).await.unwrap(),
        pi_durable::harness::AbortResult::Aborted
    );
    chat.turn("next", "ok").await;
    let record = submission.status(ctx()).await.unwrap();
    assert_eq!(
        (record.status, record.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("aborted"))
    );
    assert!(!chat.kinds().await.contains(&"pi.compaction".to_owned()));
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn is_ordinary_work_idle_waits_include_it() {
    let chat = fresh().await;
    chat.history().await;
    let (gate, reached) = (Latch::new(), Latch::new());
    chat.faux
        .summary(gated(&gate, answer("SUMMARY"), Some(&reached)));
    let id = chat.compact().await;
    reached.wait().await;
    let idle = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let waiter = {
        let (root, idle) = (chat.root.clone(), idle.clone());
        tokio::spawn(async move {
            root.wait_for_idle(ctx()).await.unwrap();
            idle.store(true, Ordering::SeqCst);
        })
    };
    sleep_ms(20).await;
    assert!(!idle.load(Ordering::SeqCst));
    gate.set();
    waiter.await.unwrap();
    let record = chat.harness.get_task(id, ctx()).await.unwrap().unwrap();
    assert!(matches!(record.state, TaskState::Terminal { .. }));
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn enables_scheduling_right_after_open() {
    let chat = fresh_with({
        let mut options = OpenOptions::new();
        options.policy = policy(false, 1000, 10, 0);
        options
    })
    .await;
    let id = chat.compact().await;
    // get_task() only reads, so progress here comes from compact() itself.
    let harness = chat.harness.clone();
    wait_for(|| {
        let harness = harness.clone();
        async move {
            matches!(
                harness.get_task(id, ctx()).await.unwrap().unwrap().state,
                TaskState::Terminal { .. }
            )
        }
    })
    .await;
    assert_eq!(chat.result_json(id).await, json!({}));
    assert_eq!(chat.faux.summary_requests().len(), 0);
    chat.harness.close(ctx()).await.unwrap();
}

// ─── Compaction outcomes ──────────────────────────────────────────────────

#[tokio::test]
async fn completes_without_a_summary_when_there_is_nothing_to_compact() {
    let chat = fresh().await;
    chat.turn("hi", "hello").await;
    let id = chat.compact().await;
    assert_eq!(chat.result_json(id).await, json!({}));
    assert_eq!(chat.faux.summary_requests().len(), 0);
    assert!(chat.live().await.compactions.is_none());
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn asks_before_compact_the_first_decision_wins_a_throw_is_reported_and_skipped() {
    let chat = fresh().await;
    let seen = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    add_compaction_hook(
        &chat.registry,
        compaction_hook(|_, _| async { Err(pi_durable::Error::msg("hook broke")) }),
    );
    {
        let seen = seen.clone();
        add_compaction_hook(
            &chat.registry,
            compaction_hook(move |plan, _| {
                let seen = seen.clone();
                async move {
                    seen.lock().push(plan);
                    Ok(Some(CompactionDecision::Summary("FROM HOOK".into())))
                }
            }),
        );
    }
    add_compaction_hook(
        &chat.registry,
        compaction_hook(|_, _| async { Ok(Some(CompactionDecision::Decline)) }),
    );
    chat.history().await;
    let id = chat.root.compact(Some("why".into()), ctx()).await.unwrap();
    assert!(matches!(
        chat.outcome(id).await,
        TaskOutcome::Completed { .. }
    ));
    assert_eq!(chat.faux.summary_requests().len(), 0);
    assert!(first_user_text(&chat.messages().await).contains("<summary>\nFROM HOOK\n</summary>"));
    assert_eq!(*chat.reports.lock(), ["hook broke"]);
    let plan = seen.lock()[0].clone();
    assert_eq!(plan.reason, pi_durable::harness::CompactionReason::Manual);
    assert_eq!(plan.instructions.as_deref(), Some("why"));
    assert_eq!(
        plan.entries
            .iter()
            .map(|record| record.kind.as_str())
            .collect::<Vec<_>>(),
        [
            "pi.user",
            "pi.system",
            "pi.assistant",
            "pi.user",
            "pi.assistant"
        ]
    );
    assert_eq!(
        plan.messages
            .iter()
            .filter(|message| message["role"] != "system")
            .map(user_text)
            .collect::<Vec<_>>(),
        [
            text("u1", 100),
            text("a1", 100),
            text("u2", 100),
            text("a2", 100)
        ]
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn completes_without_a_summary_when_a_hook_declines() {
    let chat = fresh().await;
    decline_hook(&chat.registry);
    chat.history().await;
    let id = chat.compact().await;
    assert_eq!(chat.result_json(id).await, json!({}));
    assert_eq!(chat.faux.summary_requests().len(), 0);
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_with_no_model_without_a_configured_model() {
    let chat = fresh().await;
    chat.history().await;
    chat.root
        .configure(
            pi_durable::harness::AgentChange {
                model: pi_durable::harness::Change::Clear,
                ..Default::default()
            },
            ctx(),
        )
        .await
        .unwrap();
    let id = chat.compact().await;
    match chat.outcome(id).await {
        TaskOutcome::Failed { error, .. } => {
            assert_eq!(error.detail, Some(json!({"reason": "no_model"})))
        }
        other => panic!("{other:?}"),
    }
    assert!(chat.live().await.compactions.is_none());
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn retries_a_retryable_error_with_the_pinned_request_and_counts_every_attempt_once() {
    let single = fresh().await;
    single.history().await;
    single
        .root
        .configure(
            pi_durable::harness::AgentChange {
                thinking_level: pi_durable::harness::Change::Set("high".into()),
                ..Default::default()
            },
            ctx(),
        )
        .await
        .unwrap();
    single.faux.summary_msg(answer("SUMMARY"));
    let before = single.usage_input().await;
    let id = single.compact().await;
    single.outcome(id).await;
    let once = single.usage_input().await - before;
    assert!(once > 0);
    single.harness.close(ctx()).await.unwrap();

    let chat = fresh().await;
    chat.history().await;
    chat.root
        .configure(
            pi_durable::harness::AgentChange {
                thinking_level: pi_durable::harness::Change::Set("high".into()),
                ..Default::default()
            },
            ctx(),
        )
        .await
        .unwrap();
    chat.set_stream(json!({"timeoutMs": 1234, "deferred": true}));
    {
        let (root, settings) = (chat.root.clone(), chat.settings.clone());
        chat.faux.summary(step(move |_| async move {
            // Changed during the attempt: the retry still uses the pinned request.
            root.configure(
                pi_durable::harness::AgentChange {
                    thinking_level: pi_durable::harness::Change::Set("low".into()),
                    ..Default::default()
                },
                ctx(),
            )
            .await
            .unwrap();
            settings.lock().stream = Some(json!({"timeoutMs": 1}).as_object().unwrap().clone());
            failure("overloaded")
        }));
    }
    chat.faux.summary_msg(answer("SUMMARY"));
    let before = chat.usage_input().await;
    let id = chat.compact().await;
    assert!(matches!(
        chat.outcome(id).await,
        TaskOutcome::Completed { .. }
    ));
    let twice = chat.usage_input().await - before;
    assert_eq!(chat.faux.summary_requests().len(), 2);
    assert_eq!(twice, 2 * once);
    let session_id = chat
        .harness
        .session()
        .snapshot_as::<ProviderState>(provider_doc(), chat.root.id, ctx())
        .await
        .unwrap()
        .unwrap()
        .session_id;
    for request in chat.faux.summary_requests() {
        assert_eq!(request.options.reasoning.as_deref(), Some("high"));
        assert_eq!(request.options.extra["timeoutMs"], 1234);
        assert_eq!(request.options.extra["cacheRetention"], "none");
        assert_eq!(
            request.options.session_id.as_deref(),
            Some(session_id.as_str())
        );
        assert!(request.options.extra.get("deferred").is_none());
    }
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn adds_no_usage_when_a_hook_declines_or_supplies_the_summary() {
    for decision in [
        CompactionDecision::Decline,
        CompactionDecision::Summary("HOOK".into()),
    ] {
        let chat = fresh().await;
        add_compaction_hook(
            &chat.registry,
            compaction_hook(move |_, _| {
                let decision = decision.clone();
                async move { Ok(Some(decision)) }
            }),
        );
        chat.history().await;
        let before = chat.usage_input().await;
        let id = chat.compact().await;
        chat.outcome(id).await;
        assert_eq!(chat.usage_input().await - before, 0);
        chat.harness.close(ctx()).await.unwrap();
    }
}

#[tokio::test]
async fn caps_max_tokens_at_the_models_output_limit_and_sends_no_tools() {
    let chat = fresh().await;
    add_tool(&chat.registry, noop_tool("read"));
    chat.root
        .configure(tools_named(&["read"]), ctx())
        .await
        .unwrap();
    chat.history().await;
    chat.compaction(policy(false, 2000, 150, 0));
    chat.faux.summary_msg(answer("SUMMARY"));
    let id = chat.compact().await;
    chat.outcome(id).await;
    let request = &chat.faux.summary_requests()[0];
    // 0.8 * 2000 = 1600, above the model's 900.
    assert_eq!(request.options.max_tokens, Some(900));
    assert_eq!(request.messages.len(), 2);
    assert!(!request
        .messages
        .iter()
        .any(|message| message["role"] == "system" && message.get("toolsAdded").is_some()));
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_with_model_error_on_each_kind_of_unusable_summary() {
    let length = || {
        let mut message = assistant_with("partial", &[], "length");
        message["errorMessage"] = Value::Null;
        message.as_object_mut().unwrap().remove("errorMessage");
        message
    };
    let cases: Vec<(&str, Value, &str)> = vec![
        (
            "retries run out",
            failure("overloaded"),
            "Summarization failed: overloaded",
        ),
        (
            "a non-retryable error",
            failure("bad request"),
            "Summarization failed: bad request",
        ),
        (
            "a length stop",
            length(),
            "Summarization hit the token limit; the summary is incomplete",
        ),
        (
            "a tool call",
            assistant_with("", &[("c", "read", json!({}))], "stop"),
            "Summarization attempted to call a tool",
        ),
        ("empty text", answer("  "), "Summarization produced no text"),
    ];
    for (name, response, message) in cases {
        let chat = fresh().await;
        chat.history().await;
        for _ in 0..3 {
            chat.faux.summary_msg(response.clone());
        }
        let id = chat.compact().await;
        match chat.outcome(id).await {
            TaskOutcome::Failed { error, .. } => {
                assert_eq!(error.message, message, "{name}");
                assert_eq!(
                    error.detail,
                    Some(json!({"reason": "model_error"})),
                    "{name}"
                );
            }
            other => panic!("{name}: {other:?}"),
        }
        // The retry policy allows two retries after the first attempt.
        assert_eq!(
            chat.faux.summary_requests().len(),
            if name == "retries run out" { 3 } else { 1 },
            "{name}"
        );
        assert!(chat.live().await.compactions.is_none());
        assert!(!chat.kinds().await.contains(&"pi.compaction".to_owned()));
        chat.harness.close(ctx()).await.unwrap();
    }
}

// ─── Context edits and summarization ──────────────────────────────────────

#[tokio::test]
async fn summarizes_a_replaced_entrys_replacement_and_shows_it_to_the_hook() {
    let chat = fresh().await;
    chat.history().await;
    let u1 = all_entries(&chat.root).await[0].id;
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
    let messages = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    {
        let messages = messages.clone();
        add_compaction_hook(
            &chat.registry,
            compaction_hook(move |plan, _| {
                let messages = messages.clone();
                async move {
                    *messages.lock() = plan.messages;
                    Ok(None)
                }
            }),
        );
    }
    chat.faux.summary_msg(answer("SUMMARY"));
    let id = chat.compact().await;
    chat.outcome(id).await;
    assert_eq!(first_user_text(&messages.lock()), "REDACTED");
    assert!(user_text(&chat.faux.summary_requests()[0].messages[1]).contains("[User]: REDACTED"));
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn compacts_a_fork_whose_cut_falls_on_a_parent_entry() {
    let chat = fresh().await;
    chat.history().await;
    let entries = all_entries(&chat.root).await;
    let fork = chat
        .root
        .fork(
            entries.last().unwrap().id,
            pi_durable::harness::ConversationCreateOptions::new(
                pi_durable::types::ConversationOwnership::Ownerless,
            ),
            ctx(),
        )
        .await
        .unwrap();
    chat.faux.summary_msg(answer("SUMMARY"));
    let id = fork.compact(None, ctx()).await.unwrap();
    let submission = chat.placed(id).await;
    assert_eq!(
        submission.wait(ctx()).await.unwrap().status,
        SubmissionStatus::Done
    );
    let u3 = entries
        .iter()
        .find(|record| entry_user_text(record).starts_with("u3"))
        .unwrap();
    let view = fork.context(ctx(), None).await.unwrap();
    let head = view.head.clone().unwrap();
    assert_eq!(
        (head.kind.as_str(), head.head, head.conversation_id),
        ("pi.compaction", Some(u3.id), fork.id)
    );
    assert_eq!(
        view.messages[1..].iter().map(user_text).collect::<Vec<_>>(),
        [text("u3", 100), text("a3", 100)]
    );
    // The parent is untouched.
    assert!(!chat.kinds().await.contains(&"pi.compaction".to_owned()));
    // The fork's view keeps the parent entries the summary kept.
    let state = fork.view_state(ctx()).await.unwrap();
    let value = state.value().unwrap();
    assert_eq!(
        value["entries"],
        serde_json::to_value(&view.entries).unwrap()
    );
    state.dispose();
    chat.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn settles_stale_in_a_fork_reset_while_it_summarizes() {
    let chat = fresh().await;
    chat.history().await;
    let entries = all_entries(&chat.root).await;
    let fork = chat
        .root
        .fork(
            entries.last().unwrap().id,
            pi_durable::harness::ConversationCreateOptions::new(
                pi_durable::types::ConversationOwnership::Ownerless,
            ),
            ctx(),
        )
        .await
        .unwrap();
    let (gate, reached) = (Latch::new(), Latch::new());
    chat.faux
        .summary(gated(&gate, answer("SUMMARY"), Some(&reached)));
    let id = fork.compact(None, ctx()).await.unwrap();
    reached.wait().await;
    fork.reset(None, ctx()).await.unwrap();
    gate.set();
    let record = chat.placed(id).await.status(ctx()).await.unwrap();
    assert_eq!(
        (record.status, record.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("stale"))
    );
    assert_eq!(
        fork.context(ctx(), None).await.unwrap().head.unwrap().kind,
        "pi.reset"
    );
    chat.harness.close(ctx()).await.unwrap();
}

#[allow(unused)]
fn unused(_: LiveState) {
    let _ = live_doc;
}
