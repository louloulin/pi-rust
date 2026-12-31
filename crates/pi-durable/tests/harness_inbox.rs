//! Port of the inbox cases of `test/harness-inbox.test.ts`: busy submissions queue, boundary placement, steering and
//! follow-up queue modes, queued resets, stale head writes, handoffs and what survives a failed run or a reopen.
//!
//! Not ported (reason):
//! - "commits inbox changes as positional Chord operations and a base when empty", "withdraws a middle item with one
//!   positional removal", "stores the inbox as a base exactly when it becomes empty" and the `checkpointWhen`
//!   assertions: they read Chord delta ops from commit publications (`subscribeCommits` and `documentChanges`), which
//!   the Rust Session does not expose in that form; the queue contents they imply are asserted through the
//!   `pi.inbox` snapshot in the other cases.
//! - The `usage` describe block: `harness_tasks` covers the usage ledger and inspect cases.
//! - SQLite reopen uses `MemoryStorage::reopen`.
//!
//! The TS gated faux response (`reached`/`release`) becomes `Step::Gated` plus polling `Faux::calls()`.

mod harness_more_support;
mod harness_support;
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use harness_more_support::*;
use harness_support::*;
use pi_durable::harness::inbox::{inbox_doc, InboxMode, InboxState};
use pi_durable::harness::live::LiveState;
use pi_durable::harness::{
    AbortResult, Conversation, Harness, QueueMode, SubmissionDraft, ToolControl,
    ToolExecutionResult, WhenBusy,
};
use pi_durable::ids::{EntryId, SubmissionId};
use pi_durable::types::{DraftHead, EntryDraft, EntryRecord, SubmissionRecord, SubmissionStatus};
use serde_json::{json, Value};
use tokio::sync::Notify;

/// A model step held until the returned notify is signalled (or the request is aborted).
fn gated(setup: &Setup, message: Value) -> Arc<Notify> {
    let release = Arc::new(Notify::new());
    setup.faux.push(Step::Gated(release.clone(), message));
    release
}

/// Wait until the model has been asked `n` times.
async fn reached(setup: &Setup, n: usize) {
    let faux = setup.faux.clone();
    wait_for(|| {
        let faux = faux.clone();
        async move { faux.calls() >= n }
    })
    .await;
}

/// A write that affects model context, so it queues while busy; a data-only write would be appended at once.
fn queued_note(text: &str) -> EntryDraft {
    let mut entry = EntryDraft::new("note");
    entry.model = Some(vec![
        json!({"role": "user", "content": text, "timestamp": 0}),
    ]);
    entry
}

fn summary(head: EntryId) -> EntryDraft {
    let mut entry = EntryDraft::new("summary");
    entry.head = Some(DraftHead::Entry(head));
    entry
}

fn hold() -> Value {
    call("hold", "c1")
}

/// Register a `hold` tool whose calls wait for `latch` and then return `result`.
fn hold_tool(setup: &Setup, latch: &Latch, result: ToolExecutionResult) {
    let latch = latch.clone();
    add_tool(
        &setup.registry,
        tool("hold", move |_, _, _| {
            let (latch, result) = (latch.clone(), result.clone());
            async move {
                latch.wait().await;
                Ok(result)
            }
        }),
    );
}

fn empty_result() -> ToolExecutionResult {
    ToolExecutionResult {
        output: Some(vec![]),
        ..Default::default()
    }
}

fn control(control: ToolControl) -> ToolExecutionResult {
    ToolExecutionResult {
        output: Some(vec![]),
        control: Some(control),
        ..Default::default()
    }
}

async fn status(harness: &Harness, id: SubmissionId) -> SubmissionRecord {
    harness
        .submission(id, ctx())
        .await
        .unwrap()
        .expect("submission")
        .status(ctx())
        .await
        .unwrap()
}

/// Kind and text of each entry, skipping system entries.
fn transcript(entries: &[EntryRecord]) -> Vec<String> {
    entries
        .iter()
        .filter(|entry| entry.kind != "pi.system")
        .map(|entry| {
            let message = entry.model.as_ref().and_then(|model| model.first());
            let text = message
                .filter(|message| message["role"] != "toolResult")
                .map(text_of)
                .filter(|text| !text.is_empty());
            match text {
                Some(text) => format!("{}:{text}", entry.kind),
                None => entry.kind.clone(),
            }
        })
        .collect()
}

async fn inbox(harness: &Harness, root: &Conversation) -> Vec<(SubmissionId, InboxMode)> {
    let state: InboxState = harness
        .session()
        .snapshot_as::<InboxState>(inbox_doc(), root.id, ctx())
        .await
        .unwrap()
        .unwrap_or_default();
    state
        .items
        .into_iter()
        .map(|item| (item.id, item.mode))
        .collect()
}

async fn live_state(harness: &Harness, root: &Conversation) -> LiveState {
    harness
        .session()
        .snapshot_as::<LiveState>(pi_durable::harness::live::live_doc(), root.id, ctx())
        .await
        .unwrap()
        .unwrap_or_default()
}

async fn tool_running(harness: &Harness, root: &Conversation) {
    let (harness, root) = (harness.clone(), root.clone());
    wait_for(|| {
        let (harness, root) = (harness.clone(), root.clone());
        async move {
            live_state(&harness, &root)
                .await
                .tools
                .is_some_and(|tools| {
                    tools.first().is_some_and(|slot| {
                        serde_json::to_value(slot).unwrap()["status"] == "running"
                    })
                })
        }
    })
    .await;
}

fn busy(text: &str, when_busy: WhenBusy) -> SubmissionDraft {
    SubmissionDraft::input(text).with_when_busy(when_busy)
}

fn answers_of(entries: &[EntryRecord]) -> Vec<EntryId> {
    entries
        .iter()
        .filter(|entry| entry.kind == "pi.assistant")
        .map(|entry| entry.id)
        .collect()
}

fn invalid_request() -> Value {
    error_message("invalid request")
}

#[tokio::test]
async fn queues_busy_submissions_and_places_writes_before_user_items_at_the_final_boundary_one_follow_up_per_run(
) {
    let setup = setup();
    let first = gated(&setup, assistant("first"));
    setup
        .faux
        .respond([assistant("second"), assistant("third")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let f1 = root
        .submit(SubmissionDraft::input("f1"), ctx())
        .await
        .unwrap();
    let write = root
        .submit(SubmissionDraft::write(queued_note("w")), ctx())
        .await
        .unwrap();
    let f2 = root
        .submit(busy("f2", WhenBusy::FollowUp), ctx())
        .await
        .unwrap();
    for submission in [&f1, &write, &f2] {
        assert_eq!(
            status(&harness, submission.id).await.status,
            SubmissionStatus::Queued
        );
    }
    assert_eq!(
        inbox(&harness, &root).await,
        [
            (f1.id, InboxMode::FollowUp),
            (write.id, InboxMode::Write),
            (f2.id, InboxMode::FollowUp)
        ]
    );
    assert_eq!(transcript(&all_entries(&root).await), ["pi.user:a"]);

    first.notify_one();
    f2.wait(ctx()).await.unwrap();
    assert_eq!(
        transcript(&all_entries(&root).await),
        [
            "pi.user:a",
            "pi.assistant:first",
            "note:w",
            "pi.user:f1",
            "pi.assistant:second",
            "pi.user:f2",
            "pi.assistant:third"
        ]
    );
    let answers = answers_of(&all_entries(&root).await);
    let record = status(&harness, input.id).await;
    assert_eq!(
        (record.status, record.answer),
        (SubmissionStatus::Done, Some(answers[0]))
    );
    assert_eq!(
        status(&harness, write.id).await.status,
        SubmissionStatus::Done
    );
    let record = status(&harness, f1.id).await;
    assert_eq!(
        (record.status, record.answer),
        (SubmissionStatus::Done, Some(answers[1]))
    );
    let record = status(&harness, f2.id).await;
    assert_eq!(
        (record.status, record.answer),
        (SubmissionStatus::Done, Some(answers[2]))
    );
    assert!(inbox(&harness, &root).await.is_empty());
    assert_eq!(live_state(&harness, &root).await, LiveState::default());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn places_every_follow_up_in_one_successor_run_with_follow_up_mode_all() {
    let setup = setup();
    let first = gated(&setup, assistant("first"));
    setup.faux.respond([assistant("both")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    setup.settings.lock().follow_up_mode = Some(QueueMode::All);
    root.submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let f1 = root
        .submit(SubmissionDraft::input("f1"), ctx())
        .await
        .unwrap();
    let f2 = root
        .submit(SubmissionDraft::input("f2"), ctx())
        .await
        .unwrap();
    first.notify_one();
    let settled = f2.wait(ctx()).await.unwrap();
    let record = status(&harness, f1.id).await;
    assert_eq!(
        (record.status, record.answer),
        (settled.status, settled.answer)
    );
    assert!(record.entry.is_some());
    assert_eq!(
        transcript(&all_entries(&root).await),
        [
            "pi.user:a",
            "pi.assistant:first",
            "pi.user:f1",
            "pi.user:f2",
            "pi.assistant:both"
        ]
    );
    assert_eq!(setup.faux.calls(), 2);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reads_queue_modes_when_the_final_boundarys_commit_runs_on_the_session_line() {
    let setup = setup();
    let first = gated(&setup, assistant("first"));
    setup.faux.respond([assistant("both")]);
    let yielded = Arc::new(Notify::new());
    {
        let yielded = yielded.clone();
        add_gen_hooks(
            &setup.registry,
            FnGenHooks::new().on_yield(move |_, _, _| {
                let yielded = yielded.clone();
                async move {
                    yielded.notify_one();
                    Ok(None)
                }
            }),
        );
    }
    let storage = support::ControlledStorage::new();
    let (harness, root) = open_chat(storage.clone(), &setup).await;
    root.submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let f1 = root
        .submit(SubmissionDraft::input("f1"), ctx())
        .await
        .unwrap();
    let f2 = root
        .submit(SubmissionDraft::input("f2"), ctx())
        .await
        .unwrap();
    // Occupy the line, let the answer queue its boundary commit behind it, then change the mode.
    let held = storage.hold_commits();
    let occupying = {
        let root = root.clone();
        spawn_commit(root)
    };
    held.entered().await;
    first.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), yielded.notified())
        .await
        .expect("yielded");
    support::flush().await;
    setup.settings.lock().follow_up_mode = Some(QueueMode::All);
    held.release();
    occupying.await.unwrap().unwrap();
    let settled = f2.wait(ctx()).await.unwrap();
    let record = status(&harness, f1.id).await;
    assert_eq!(
        (record.status, record.answer),
        (settled.status, settled.answer)
    );
    assert_eq!(setup.faux.calls(), 2);
    harness.close(ctx()).await.unwrap();
}

fn spawn_commit(root: Conversation) -> tokio::task::JoinHandle<pi_durable::Result<()>> {
    tokio::spawn(async move {
        let id = root.id;
        root.commit(
            move |tx| async move {
                tx.append_entry(id, EntryDraft::new("note"))
                    .await
                    .map(|_| ())
            },
            ctx(),
        )
        .await
    })
}

#[tokio::test]
async fn adds_steers_to_the_run_at_the_post_tools_boundary_and_holds_follow_ups_for_the_final_boundary(
) {
    let setup = setup();
    let latch = Latch::new();
    hold_tool(&setup, &latch, empty_result());
    setup
        .faux
        .respond([hold(), assistant("after tools"), assistant("follow-up")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    tool_running(&harness, &root).await;
    let steer = root
        .submit(busy("s", WhenBusy::Steer), ctx())
        .await
        .unwrap();
    let follow_up = root
        .submit(SubmissionDraft::input("f"), ctx())
        .await
        .unwrap();
    latch.set();
    follow_up.wait(ctx()).await.unwrap();
    assert_eq!(
        transcript(&all_entries(&root).await),
        [
            "pi.user:a",
            "pi.assistant",
            "pi.tool-result",
            "pi.user:s",
            "pi.assistant:after tools",
            "pi.user:f",
            "pi.assistant:follow-up"
        ]
    );
    let answers = answers_of(&all_entries(&root).await);
    for (submission, answer) in [
        (input.id, answers[1]),
        (steer.id, answers[1]),
        (follow_up.id, answers[2]),
    ] {
        let record = status(&harness, submission).await;
        assert_eq!(
            (record.status, record.answer),
            (SubmissionStatus::Done, Some(answer))
        );
    }
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn ends_the_run_at_a_queued_reset_after_tools_and_runs_earlier_follow_ups_in_the_new_context()
{
    let setup = setup();
    let latch = Latch::new();
    hold_tool(&setup, &latch, empty_result());
    setup.faux.respond([hold()]);
    setup.faux.push(Step::Message(assistant("fresh")));
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    tool_running(&harness, &root).await;
    let follow_up = root
        .submit(SubmissionDraft::input("f"), ctx())
        .await
        .unwrap();
    root.reset(None, ctx()).await.unwrap();
    latch.set();
    follow_up.wait(ctx()).await.unwrap();
    let record = status(&harness, input.id).await;
    assert_eq!(
        (record.status, record.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("reset"))
    );
    let entries = all_entries(&root).await;
    assert_eq!(
        transcript(&entries),
        [
            "pi.user:a",
            "pi.assistant",
            "pi.tool-result",
            "pi.reset",
            "pi.user:f",
            "pi.assistant:fresh"
        ]
    );
    let reset = entries
        .iter()
        .find(|entry| entry.kind == "pi.reset")
        .unwrap();
    assert_eq!(reset.head, Some(reset.id));
    // The follow-up's request starts at the reset: the complete system baseline after the cut leads the follow-up.
    let requests: Vec<Vec<String>> = setup
        .faux
        .requests()
        .iter()
        .skip(1)
        .map(|messages| messages.iter().map(describe).collect())
        .collect();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .first()
            .is_some_and(|first| first.starts_with("system:")),
        "{requests:?}"
    );
    assert_eq!(requests[0].last().unwrap(), "user:f");
    assert_eq!(requests[0].len(), 2);
    assert_eq!(setup.faux.calls(), 2);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn places_a_queued_reset_after_the_answer_at_the_final_boundary() {
    let setup = setup();
    let first = gated(&setup, assistant("first"));
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    root.reset(Some("handoff".into()), ctx()).await.unwrap();
    first.notify_one();
    input.wait(ctx()).await.unwrap();
    harness.wait_for_idle(ctx()).await.unwrap();
    assert_eq!(
        status(&harness, input.id).await.status,
        SubmissionStatus::Done
    );
    assert_eq!(
        transcript(&all_entries(&root).await),
        ["pi.user:a", "pi.assistant:first", "pi.reset:handoff"]
    );
    let messages = root.context(ctx(), None).await.unwrap().messages;
    assert_eq!(messages.len(), 1);
    assert_eq!(
        (messages[0]["role"].clone(), messages[0]["content"].clone()),
        (json!("user"), json!("handoff"))
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn resets_an_idle_conversation_at_once_with_or_without_handoff_text() {
    let setup = setup();
    let (harness, root) = open_chat(memory(), &setup).await;
    let id = root.id;
    root.commit(
        move |tx| async move {
            tx.append_entry(id, EntryDraft::new("note"))
                .await
                .map(|_| ())
        },
        ctx(),
    )
    .await
    .unwrap();
    root.reset(None, ctx()).await.unwrap();
    let view = root.context(ctx(), None).await.unwrap();
    let head = view.head.expect("head");
    assert_eq!(head.kind, "pi.reset");
    assert!(head.model.is_none());
    assert!(view.messages.is_empty());
    root.reset(Some("carry on".into()), ctx()).await.unwrap();
    let view = root.context(ctx(), None).await.unwrap();
    let head = view.head.expect("head");
    assert_eq!(head.head, Some(head.id));
    assert_eq!(view.messages.len(), 1);
    assert_eq!(
        (
            view.messages[0]["role"].clone(),
            view.messages[0]["content"].clone()
        ),
        (json!("user"), json!("carry on"))
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn makes_a_queued_head_write_stale_when_it_targets_an_entry_before_the_active_range() {
    let setup = setup();
    let first = gated(&setup, assistant("first"));
    setup.faux.respond([assistant("second")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let id = root.id;
    let old = root
        .commit(
            move |tx| async move { tx.append_entry(id, EntryDraft::new("note")).await },
            ctx(),
        )
        .await
        .unwrap();
    root.reset(None, ctx()).await.unwrap();
    let reset = root.context(ctx(), None).await.unwrap().head.unwrap();
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let stale = root
        .submit(SubmissionDraft::write(summary(old.id)), ctx())
        .await
        .unwrap();
    let fresh = root
        .submit(SubmissionDraft::write(summary(reset.id)), ctx())
        .await
        .unwrap();
    first.notify_one();
    input.wait(ctx()).await.unwrap();
    let record = status(&harness, stale.id).await;
    assert_eq!(
        (record.status, record.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("stale"))
    );
    assert_eq!(
        status(&harness, fresh.id).await.status,
        SubmissionStatus::Done
    );
    assert!(inbox(&harness, &root).await.is_empty());

    // The fresh summary's marker starts the range at the reset: a target inside the range is not stale, even when it
    // is older than the marker itself.
    let inside = all_entries(&root)
        .await
        .into_iter()
        .find(|entry| entry.kind == "pi.user")
        .unwrap();
    let second = root
        .submit(SubmissionDraft::input("b"), ctx())
        .await
        .unwrap();
    let kept = root
        .submit(SubmissionDraft::write(summary(inside.id)), ctx())
        .await
        .unwrap();
    second.wait(ctx()).await.unwrap();
    assert_eq!(
        status(&harness, kept.id).await.status,
        SubmissionStatus::Done
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn makes_a_head_write_stale_behind_a_reset_placed_earlier_in_the_same_boundary() {
    let setup = setup();
    let first = gated(&setup, assistant("first"));
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let target = all_entries(&root).await[0].clone();
    root.reset(None, ctx()).await.unwrap();
    let summary = root
        .submit(SubmissionDraft::write(summary(target.id)), ctx())
        .await
        .unwrap();
    first.notify_one();
    input.wait(ctx()).await.unwrap();
    let record = status(&harness, summary.id).await;
    assert_eq!(
        (record.status, record.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("stale"))
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn ends_the_run_with_a_pi_reset_entry_when_a_tool_requests_a_handoff() {
    let setup = setup();
    let latch = Latch::new();
    latch.set();
    hold_tool(
        &setup,
        &latch,
        control(ToolControl {
            handoff: Some("continue here".into()),
            ..Default::default()
        }),
    );
    setup.faux.respond([hold()]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let settled = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let entries = all_entries(&root).await;
    let calling = entries
        .iter()
        .find(|entry| entry.kind == "pi.assistant")
        .unwrap();
    assert_eq!(
        (settled.status, settled.answer),
        (SubmissionStatus::Done, Some(calling.id))
    );
    assert_eq!(
        transcript(&entries),
        [
            "pi.user:a",
            "pi.assistant",
            "pi.tool-result",
            "pi.reset:continue here"
        ]
    );
    assert_eq!(
        entries.last().unwrap().head,
        Some(entries.last().unwrap().id)
    );
    assert_eq!(setup.faux.calls(), 1);
    harness.wait_for_idle(ctx()).await.unwrap();
    assert_eq!(live_state(&harness, &root).await, LiveState::default());
    harness.close(ctx()).await.unwrap();
}

fn continue_once(more: &'static str) -> FnGenHooks {
    let yields = Arc::new(AtomicUsize::new(0));
    FnGenHooks::new().on_yield(move |_, _, _| {
        let first = yields.fetch_add(1, Ordering::SeqCst) == 0;
        async move { Ok(first.then(|| json!(more))) }
    })
}

#[tokio::test]
async fn drops_an_on_yield_continuation_when_the_final_boundary_selects_a_follow_up() {
    let setup = setup();
    let first = gated(&setup, assistant("first"));
    setup.faux.respond([assistant("second")]);
    add_gen_hooks(&setup.registry, continue_once("more"));
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let follow_up = root
        .submit(SubmissionDraft::input("f"), ctx())
        .await
        .unwrap();
    first.notify_one();
    follow_up.wait(ctx()).await.unwrap();
    assert_eq!(
        status(&harness, input.id).await.status,
        SubmissionStatus::Done
    );
    assert_eq!(
        transcript(&all_entries(&root).await),
        [
            "pi.user:a",
            "pi.assistant:first",
            "pi.user:f",
            "pi.assistant:second"
        ]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn withdraws_a_queued_submission_and_removes_its_item() {
    let setup = setup();
    let first = gated(&setup, assistant("first"));
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let kept = root
        .submit(SubmissionDraft::write(queued_note("kept")), ctx())
        .await
        .unwrap();
    let withdrawn = root
        .submit(SubmissionDraft::input("f"), ctx())
        .await
        .unwrap();
    assert_eq!(withdrawn.abort(ctx()).await.unwrap(), AbortResult::Aborted);
    let settled = withdrawn.wait(ctx()).await.unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("aborted"))
    );
    assert_eq!(inbox(&harness, &root).await, [(kept.id, InboxMode::Write)]);
    first.notify_one();
    input.wait(ctx()).await.unwrap();
    assert_eq!(
        status(&harness, kept.id).await.status,
        SubmissionStatus::Done
    );
    assert_eq!(setup.faux.calls(), 1);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn leaves_queued_items_after_a_failed_run_until_the_next_submission_places_them_in_order() {
    let setup = setup();
    let failing = gated(&setup, invalid_request());
    setup.faux.respond([assistant("for f"), assistant("for g")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let f = root
        .submit(SubmissionDraft::input("f"), ctx())
        .await
        .unwrap();
    failing.notify_one();
    let settled = input.wait(ctx()).await.unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("model_error"))
    );
    harness.wait_for_idle(ctx()).await.unwrap();
    assert_eq!(
        status(&harness, f.id).await.status,
        SubmissionStatus::Queued
    );
    assert_eq!(inbox(&harness, &root).await, [(f.id, InboxMode::FollowUp)]);

    // Idle with a queued item: the new input queues behind it, and a final boundary places the older one first.
    let g = root
        .submit(busy("g", WhenBusy::Reject), ctx())
        .await
        .unwrap();
    g.wait(ctx()).await.unwrap();
    assert_eq!(status(&harness, f.id).await.status, SubmissionStatus::Done);
    let entries = transcript(&all_entries(&root).await);
    assert_eq!(
        &entries[entries.len() - 4..],
        [
            "pi.user:f",
            "pi.assistant:for f",
            "pi.user:g",
            "pi.assistant:for g"
        ]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn keeps_queued_submissions_across_reopen_and_settles_them_afterwards() {
    let setup = setup();
    let _first = gated(&setup, assistant("first"));
    setup
        .faux
        .respond([assistant("first again"), assistant("f")]);
    let storage = memory();
    let (harness, root) = open_chat(storage.clone(), &setup).await;
    root.submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let f = root
        .submit(SubmissionDraft::input("f"), ctx())
        .await
        .unwrap()
        .id;
    harness.close(ctx()).await.unwrap();

    storage.reopen();
    let (harness, root) = open_chat(storage, &setup).await;
    harness.resume().unwrap();
    let settled = harness
        .submission(f, ctx())
        .await
        .unwrap()
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    let entries = transcript(&all_entries(&root).await);
    assert_eq!(
        &entries[entries.len() - 2..],
        ["pi.user:f", "pi.assistant:f"]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn settles_a_stale_write_at_once_while_idle_and_a_queued_one_behind_waiting_items() {
    let setup = setup();
    let failing = gated(&setup, invalid_request());
    setup.faux.respond([assistant("for f")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let id = root.id;
    let old = root
        .commit(
            move |tx| async move { tx.append_entry(id, EntryDraft::new("note")).await },
            ctx(),
        )
        .await
        .unwrap();
    root.reset(None, ctx()).await.unwrap();
    let before = all_entries(&root).await.len();
    let idle = root
        .submit(SubmissionDraft::write(summary(old.id)), ctx())
        .await
        .unwrap();
    let settled = idle.wait(ctx()).await.unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("stale"))
    );
    assert_eq!(all_entries(&root).await.len(), before);

    // After a failed run, a follow-up waits; a stale write queues behind it and the boundary rejects it.
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let f = root
        .submit(SubmissionDraft::input("f"), ctx())
        .await
        .unwrap();
    failing.notify_one();
    input.wait(ctx()).await.unwrap();
    harness.wait_for_idle(ctx()).await.unwrap();
    let queued = root
        .submit(SubmissionDraft::write(summary(old.id)), ctx())
        .await
        .unwrap();
    let settled = queued.wait(ctx()).await.unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("stale"))
    );
    assert_eq!(f.wait(ctx()).await.unwrap().status, SubmissionStatus::Done);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn keeps_an_on_yield_continuation_across_a_queued_plain_write_with_the_runs_original_input() {
    let setup = setup();
    let first = gated(&setup, assistant("first"));
    setup.faux.respond([assistant("second")]);
    add_gen_hooks(&setup.registry, continue_once("more"));
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let write = root
        .submit(SubmissionDraft::write(queued_note("w")), ctx())
        .await
        .unwrap();
    first.notify_one();
    input.wait(ctx()).await.unwrap();
    let entries = all_entries(&root).await;
    assert_eq!(
        transcript(&entries),
        [
            "pi.user:a",
            "pi.assistant:first",
            "note:w",
            "pi.user:more",
            "pi.assistant:second"
        ]
    );
    let record = status(&harness, input.id).await;
    assert_eq!(
        (record.status, record.answer),
        (SubmissionStatus::Done, Some(entries.last().unwrap().id))
    );
    assert_eq!(
        status(&harness, write.id).await.status,
        SubmissionStatus::Done
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn drops_an_on_yield_continuation_for_a_queued_reset() {
    let setup = setup();
    let first = gated(&setup, assistant("first"));
    add_gen_hooks(
        &setup.registry,
        FnGenHooks::new().on_yield(|_, _, _| async { Ok(Some(json!("more"))) }),
    );
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    root.reset(None, ctx()).await.unwrap();
    first.notify_one();
    input.wait(ctx()).await.unwrap();
    harness.wait_for_idle(ctx()).await.unwrap();
    assert_eq!(
        status(&harness, input.id).await.status,
        SubmissionStatus::Done
    );
    assert_eq!(
        transcript(&all_entries(&root).await),
        ["pi.user:a", "pi.assistant:first", "pi.reset"]
    );
    assert_eq!(setup.faux.calls(), 1);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn adds_every_steer_to_the_run_at_the_post_tools_boundary_with_steering_mode_all() {
    let setup = setup();
    let latch = Latch::new();
    hold_tool(&setup, &latch, empty_result());
    setup
        .faux
        .respond([hold(), assistant("after tools"), assistant("follow-up")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    setup.settings.lock().steering_mode = Some(QueueMode::All);
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    tool_running(&harness, &root).await;
    let s1 = root
        .submit(busy("s1", WhenBusy::Steer), ctx())
        .await
        .unwrap();
    let f = root
        .submit(SubmissionDraft::input("f"), ctx())
        .await
        .unwrap();
    let s2 = root
        .submit(busy("s2", WhenBusy::Steer), ctx())
        .await
        .unwrap();
    latch.set();
    f.wait(ctx()).await.unwrap();
    let entries = all_entries(&root).await;
    assert_eq!(
        transcript(&entries),
        [
            "pi.user:a",
            "pi.assistant",
            "pi.tool-result",
            "pi.user:s1",
            "pi.user:s2",
            "pi.assistant:after tools",
            "pi.user:f",
            "pi.assistant:follow-up"
        ]
    );
    let answers = answers_of(&entries);
    for submission in [input.id, s1.id, s2.id] {
        let record = status(&harness, submission).await;
        assert_eq!(
            (record.status, record.answer),
            (SubmissionStatus::Done, Some(answers[1]))
        );
    }
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn queues_an_idle_steer_behind_waiting_items_and_places_it_with_the_first_follow_up_in_id_order(
) {
    let setup = setup();
    let failing = gated(&setup, invalid_request());
    setup.faux.respond([assistant("both")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let f = root
        .submit(SubmissionDraft::input("f"), ctx())
        .await
        .unwrap();
    failing.notify_one();
    input.wait(ctx()).await.unwrap();
    harness.wait_for_idle(ctx()).await.unwrap();
    let steer = root
        .submit(busy("s", WhenBusy::Steer), ctx())
        .await
        .unwrap();
    let settled = steer.wait(ctx()).await.unwrap();
    let record = status(&harness, f.id).await;
    assert_eq!(
        (record.status, record.answer),
        (SubmissionStatus::Done, settled.answer)
    );
    let entries = transcript(&all_entries(&root).await);
    assert_eq!(
        &entries[entries.len() - 3..],
        ["pi.user:f", "pi.user:s", "pi.assistant:both"]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn starts_a_queued_follow_up_after_a_terminating_round() {
    let setup = setup();
    let latch = Latch::new();
    hold_tool(
        &setup,
        &latch,
        control(ToolControl {
            terminate: true,
            ..Default::default()
        }),
    );
    setup.faux.respond([hold(), assistant("follow-up")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    tool_running(&harness, &root).await;
    let f = root
        .submit(SubmissionDraft::input("f"), ctx())
        .await
        .unwrap();
    latch.set();
    f.wait(ctx()).await.unwrap();
    let entries = all_entries(&root).await;
    let calling = entries
        .iter()
        .find(|entry| entry.kind == "pi.assistant")
        .unwrap();
    let record = status(&harness, input.id).await;
    assert_eq!(
        (record.status, record.answer),
        (SubmissionStatus::Done, Some(calling.id))
    );
    assert_eq!(
        transcript(&entries),
        [
            "pi.user:a",
            "pi.assistant",
            "pi.tool-result",
            "pi.user:f",
            "pi.assistant:follow-up"
        ]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn writes_the_last_handoff_in_call_order_and_then_runs_queued_follow_ups_in_the_new_context()
{
    let setup = setup();
    let first_latch = Latch::new();
    let second_latch = Latch::new();
    hold_tool(
        &setup,
        &first_latch,
        control(ToolControl {
            handoff: Some("one".into()),
            ..Default::default()
        }),
    );
    {
        let second_latch = second_latch.clone();
        add_tool(
            &setup.registry,
            tool("later", move |_, _, _| {
                let second_latch = second_latch.clone();
                async move {
                    second_latch.wait().await;
                    Ok(control(ToolControl {
                        handoff: Some("two".into()),
                        ..Default::default()
                    }))
                }
            }),
        );
    }
    setup.faux.respond([
        calls(&[("hold", json!({}), "c1"), ("later", json!({}), "c2")]),
        assistant("follow-up"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    tool_running(&harness, &root).await;
    let f = root
        .submit(SubmissionDraft::input("f"), ctx())
        .await
        .unwrap();
    second_latch.set();
    {
        let (harness, root) = (harness.clone(), root.clone());
        wait_for(|| {
            let (harness, root) = (harness.clone(), root.clone());
            async move {
                live_state(&harness, &root)
                    .await
                    .tools
                    .is_some_and(|tools| {
                        tools.get(1).is_some_and(|slot| {
                            serde_json::to_value(slot).unwrap()["status"] == "done"
                        })
                    })
            }
        })
        .await;
    }
    first_latch.set();
    f.wait(ctx()).await.unwrap();
    assert_eq!(
        status(&harness, input.id).await.status,
        SubmissionStatus::Done
    );
    let entries = transcript(&all_entries(&root).await);
    assert_eq!(
        &entries[entries.len() - 4..],
        [
            "pi.tool-result",
            "pi.reset:two",
            "pi.user:f",
            "pi.assistant:follow-up"
        ]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn leaves_the_inbox_alone_when_the_runs_task_is_aborted() {
    let setup = setup();
    let _first = gated(&setup, assistant("never"));
    let (harness, root) = open_chat(memory(), &setup).await;
    let input = root
        .submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let f = root
        .submit(SubmissionDraft::input("f"), ctx())
        .await
        .unwrap();
    let task_id = live_state(&harness, &root).await.run.expect("run").task_id;
    harness.abort_task(task_id, ctx()).await.unwrap();
    let settled = input.wait(ctx()).await.unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("aborted"))
    );
    harness.wait_for_idle(ctx()).await.unwrap();
    assert_eq!(
        status(&harness, f.id).await.status,
        SubmissionStatus::Queued
    );
    assert_eq!(inbox(&harness, &root).await, [(f.id, InboxMode::FollowUp)]);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn returns_a_queued_submission_for_its_repeated_request_id_without_a_second_item() {
    let setup = setup();
    let _first = gated(&setup, assistant("first"));
    let (harness, root) = open_chat(memory(), &setup).await;
    root.submit(SubmissionDraft::input("a"), ctx())
        .await
        .unwrap();
    reached(&setup, 1).await;
    let queued = root
        .submit(SubmissionDraft::input("f").with_request_id("r"), ctx())
        .await
        .unwrap();
    let again = root
        .submit(SubmissionDraft::input("f").with_request_id("r"), ctx())
        .await
        .unwrap();
    assert_eq!(again.id, queued.id);
    assert_eq!(
        inbox(&harness, &root).await,
        [(queued.id, InboxMode::FollowUp)]
    );
    harness.close(ctx()).await.unwrap();
}
