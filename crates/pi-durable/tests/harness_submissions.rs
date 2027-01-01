//! Port of `test/harness-submissions.test.ts`.
//!
//! Not ported:
//! - "rejects a wait whose submission read spans the start of close": needs a Storage subclass that holds
//!   `submission()` reads; the shared `ControlledStorage` has no such hook.
//! - "reacquires a submission after reopen" runs over `MemoryStorage::reopen` instead of SQLite (the durability
//!   path is the same Storage contract; the SQLite file round trip is covered by the storage tests).
//! - The compile-time typing assertions of "appends and reads typed entries through tokens" (`const n: number`).
//! - The `UserEntry` timestamp from `setup.now` is checked through a local `open_chat_at` with a fixed clock.

mod harness_support;
mod support;

use std::sync::Arc;

use harness_support::*;
use pi_chord::context::{with_abort_signal, AbortController};
use pi_durable::entries::{assistant_entry, define_entry, user_entry};
use pi_durable::harness::generation::generation_task;
use pi_durable::harness::live::{live_doc, LiveState};
use pi_durable::harness::{
    AbortResult, AgentChange, Change, Conversation, ConversationCreateOptions, Harness,
    HarnessOptions, ModelRef, Models, SubmissionDraft, WhenBusy,
};
use pi_durable::ids::{EntryId, SubmissionId};
use pi_durable::types::{
    ConversationOwnership, EntryDraft, Storage, SubmissionCreate, SubmissionKind,
    SubmissionSettlement, SubmissionStatus, TaskOptions, TaskOwnership, TaskStatus,
};
use pi_durable::Error;
use serde_json::json;
use support::ControlledStorage;
use tokio::sync::Notify;

/// `openChat` with a fixed clock.
async fn open_chat_at(
    storage: Arc<dyn Storage>,
    setup: &Setup,
    now: u64,
) -> (Harness, Conversation) {
    let models: Models = setup.faux.clone();
    let settings = setup.settings.clone();
    let mut options = HarnessOptions::new(models, setup.registry.clone());
    options.settings = Some(Arc::new(move || settings.lock().clone()));
    options.now = Some(Arc::new(move || now));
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

async fn live_of(harness: &Harness, conversation: &Conversation) -> LiveState {
    harness
        .session()
        .snapshot_as::<LiveState>(live_doc(), conversation.id, ctx())
        .await
        .unwrap()
        .expect("pi.live")
}

fn note() -> EntryDraft {
    let mut entry = EntryDraft::new("note");
    entry.data = Some(json!({"text": "x"}));
    entry
}

#[tokio::test]
async fn appends_an_idle_write_and_settles_it_done_without_a_turn() {
    let setup = setup();
    let (harness, root) = open_chat(support::ControlledStorage::new(), &setup).await;
    let submission = root
        .submit(SubmissionDraft::write(note()), ctx())
        .await
        .unwrap();
    let settled = submission.wait(ctx()).await.unwrap();
    assert_eq!(settled.id, submission.id);
    assert_eq!(settled.conversation_id, root.id);
    assert_eq!(settled.kind, SubmissionKind::Write);
    assert_eq!(settled.status, SubmissionStatus::Done);
    let entry_id = settled.entry.expect("entry");
    assert!(settled.answer.is_none() && settled.reason.is_none() && settled.request_id.is_none());
    let entries = all_entries(&root).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, entry_id);
    assert_eq!(entries[0].kind, "note");
    assert_eq!(entries[0].data, Some(json!({"text": "x"})));
    assert_eq!(live_of(&harness, &root).await, LiveState::default());
    assert!(harness.inspect(ctx()).await.unwrap().tasks.is_empty());
    assert_eq!(setup.faux.calls(), 0);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn places_idle_input_and_rejects_busy_input_with_when_busy_reject_without_writing() {
    let setup = setup();
    let reached_model = Arc::new(Notify::new());
    setup.faux.push(Step::Hang(reached_model.clone()));
    let storage = ControlledStorage::new();
    let (harness, root) = open_chat_at(storage.clone(), &setup, 42).await;
    let submission = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap();
    reached_model.notified().await;
    let record = submission.status(ctx()).await.unwrap();
    assert_eq!(record.status, SubmissionStatus::Placed);
    let placed = all_entries(&root)
        .await
        .into_iter()
        .find(|entry| Some(entry.id) == record.entry)
        .unwrap();
    assert_eq!(
        placed.model,
        Some(vec![
            json!({"role": "user", "content": "hi", "timestamp": 42})
        ])
    );
    let live = live_of(&harness, &root).await;
    let run = live.run.expect("run");
    assert_eq!(run.inputs, [submission.id]);
    assert_eq!(
        harness
            .get_task(run.task_id, ctx())
            .await
            .unwrap()
            .unwrap()
            .kind,
        "pi.generation"
    );

    let commits = storage.commit_count();
    let rejected = root
        .submit(
            SubmissionDraft::input("again").with_when_busy(WhenBusy::Reject),
            ctx(),
        )
        .await;
    assert!(matches!(rejected, Err(Error::ConversationBusy(id)) if id == root.id));
    assert_eq!(storage.commit_count(), commits);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn deduplicates_request_ids_per_conversation_before_any_write() {
    let setup = setup();
    let reached_model = Arc::new(Notify::new());
    setup.faux.push(Step::Hang(reached_model.clone()));
    let storage = ControlledStorage::new();
    let (harness, root) = open_chat(storage.clone(), &setup).await;
    let first = root
        .submit(SubmissionDraft::input("hi").with_request_id("r1"), ctx())
        .await
        .unwrap();
    reached_model.notified().await;
    let commits = storage.commit_count();
    // Deduplication runs before the busy check.
    let again = root
        .submit(
            SubmissionDraft::input("different").with_request_id("r1"),
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(again.id, first.id);
    assert_eq!(storage.commit_count(), commits);
    support::expect_err_contains(
        root.submit(
            SubmissionDraft::write(EntryDraft::new("note")).with_request_id("r1"),
            ctx(),
        )
        .await
        .map(|_| ()),
        "Request r1 already identifies a submission of type input",
    );
    let record = first.status(ctx()).await.unwrap();
    assert_eq!(record.request_id.as_deref(), Some("r1"));
    assert_eq!(record.status, SubmissionStatus::Placed);

    let other = harness
        .create_conversation(
            ConversationCreateOptions::new(ConversationOwnership::Ownerless),
            ctx(),
        )
        .await
        .unwrap();
    let write = other
        .submit(
            SubmissionDraft::write(EntryDraft::new("note")).with_request_id("r1"),
            ctx(),
        )
        .await
        .unwrap();
    assert_ne!(write.id, first.id);
    let repeated = other
        .submit(
            SubmissionDraft::write(EntryDraft::new("note")).with_request_id("r1"),
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(repeated.id, write.id);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reports_abort_results_and_looks_submissions_up_by_conversation() {
    let setup = setup();
    let release = Arc::new(Notify::new());
    setup
        .faux
        .push(Step::Gated(release.clone(), assistant("answer")));
    let (harness, root) = open_chat(support::ControlledStorage::new(), &setup).await;
    let submission = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap();
    assert_eq!(
        submission.abort(ctx()).await.unwrap(),
        AbortResult::AlreadyPlaced
    );
    assert_eq!(
        harness
            .abort_submission(submission.id, ctx(), Some(root.id))
            .await
            .unwrap(),
        AbortResult::AlreadyPlaced
    );
    let other = harness
        .create_conversation(
            ConversationCreateOptions::new(ConversationOwnership::Ownerless),
            ctx(),
        )
        .await
        .unwrap();
    assert_eq!(
        harness
            .abort_submission(submission.id, ctx(), Some(other.id))
            .await
            .unwrap(),
        AbortResult::NotFound
    );
    assert_eq!(
        harness
            .abort_submission(SubmissionId(999_999), ctx(), None)
            .await
            .unwrap(),
        AbortResult::NotFound
    );
    assert!(harness
        .submission(SubmissionId(999_999), ctx())
        .await
        .unwrap()
        .is_none());

    release.notify_one();
    submission.wait(ctx()).await.unwrap();
    assert_eq!(submission.abort(ctx()).await.unwrap(), AbortResult::Settled);
    assert_eq!(
        harness
            .abort_submission(submission.id, ctx(), None)
            .await
            .unwrap(),
        AbortResult::Settled
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn cancels_only_a_wait_and_rejects_pending_waits_on_close() {
    let setup = setup();
    let reached_model = Arc::new(Notify::new());
    setup.faux.push(Step::Hang(reached_model.clone()));
    let (harness, root) = open_chat(support::ControlledStorage::new(), &setup).await;
    let submission = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap();
    reached_model.notified().await;
    let controller = AbortController::new();
    let cancelled = tokio::spawn({
        let submission = submission.clone();
        let context = with_abort_signal(controller.signal(), ctx());
        async move { submission.wait(&context).await }
    });
    let pending = tokio::spawn({
        let submission = submission.clone();
        async move { submission.wait(ctx()).await }
    });
    // Both waits registered: neither settles yet.
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    controller.abort("stop waiting");
    let error = cancelled.await.unwrap().unwrap_err();
    assert!(error.to_string().contains("stop waiting"), "{error}");
    assert_eq!(
        submission.status(ctx()).await.unwrap().status,
        SubmissionStatus::Placed
    );
    harness.close(ctx()).await.unwrap();
    let error = pending.await.unwrap().unwrap_err();
    assert!(error.to_string().contains("Harness is closed"), "{error}");
}

#[tokio::test]
async fn reacquires_a_submission_after_reopen_and_settles_it_durably() {
    let setup = setup();
    // The first process never answers; the reopened one does.
    let reached_model = Arc::new(Notify::new());
    setup.faux.push(Step::Hang(reached_model.clone()));
    setup.faux.push(Step::Message(assistant("after reopen")));
    let storage = memory();
    let (harness, root) = open_chat(storage.clone(), &setup).await;
    let id = root
        .submit(SubmissionDraft::input("hi").with_request_id("print"), ctx())
        .await
        .unwrap()
        .id;
    reached_model.notified().await;
    harness.close(ctx()).await.unwrap();

    storage.reopen();
    let (harness, root) = open_chat(storage.clone(), &setup).await;
    let submission = harness.submission(id, ctx()).await.unwrap().unwrap();
    assert_eq!(
        submission.status(ctx()).await.unwrap().status,
        SubmissionStatus::Placed
    );
    harness.resume().unwrap();
    let settled = submission.wait(ctx()).await.unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    assert_eq!(settled.kind, SubmissionKind::Input);
    harness.close(ctx()).await.unwrap();

    storage.reopen();
    let (harness, root2) = open_chat(storage.clone(), &setup).await;
    assert_eq!(root2.id, root.id);
    let again = harness
        .submission(id, ctx())
        .await
        .unwrap()
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(again, settled);
    let repeated = root2
        .submit(SubmissionDraft::input("hi").with_request_id("print"), ctx())
        .await
        .unwrap();
    assert_eq!(repeated.id, id);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn enables_scheduling_when_a_caller_submits_or_waits() {
    let setup = setup();
    setup.faux.push(Step::Message(assistant("answer")));
    let (harness, root) = open_chat(support::ControlledStorage::new(), &setup).await;
    // No resume(): submitting asks for progress.
    let settled = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    harness.close(ctx()).await.unwrap();

    let passive_setup = harness_support::setup();
    let (passive, passive_root) =
        open_chat(support::ControlledStorage::new(), &passive_setup).await;
    let task_id = passive_root
        .commit(
            move |tx| async move {
                tx.create_task(
                    generation_task(),
                    json!({}),
                    TaskOptions::new(TaskOwnership::Conversation),
                )
                .await
            },
            ctx(),
        )
        .await
        .unwrap();
    // A committed task alone does not start scheduling; waiting for it does.
    let record = passive.get_task(task_id, ctx()).await.unwrap().unwrap();
    assert_eq!(record.state.status(), TaskStatus::Pending);
    let settled = passive.wait_for_task(task_id, ctx()).await.unwrap();
    assert_eq!(settled.state.status(), TaskStatus::Terminal);
    passive.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn settles_submissions_by_their_current_record_in_the_transaction() {
    let setup = setup();
    let (harness, root) = open_chat(support::ControlledStorage::new(), &setup).await;
    let conversation_id = root.id;
    let entry = root
        .commit(
            move |tx| async move {
                Ok(tx
                    .append_entry(conversation_id, EntryDraft::new("note"))
                    .await?
                    .id)
            },
            ctx(),
        )
        .await
        .unwrap();
    let create = |status: SubmissionStatus, kind: SubmissionKind, entry: Option<EntryId>| {
        let harness = harness.clone();
        async move {
            harness
                .commit(
                    move |tx| async move {
                        Ok(tx
                            .create_submission(SubmissionCreate {
                                conversation_id,
                                request_id: None,
                                kind,
                                status,
                                entry,
                                answer: None,
                                reason: None,
                                detail: None,
                            })
                            .await?
                            .id)
                    },
                    ctx(),
                )
                .await
                .unwrap()
        }
    };
    let queued = create(SubmissionStatus::Queued, SubmissionKind::Input, None).await;
    let write = create(SubmissionStatus::Queued, SubmissionKind::Write, None).await;
    let answer = move || SubmissionSettlement::Done { answer: entry };
    support::expect_err_contains(
        root.commit(
            move |tx| async move { tx.settle_submission(queued, answer()) },
            ctx(),
        )
        .await,
        "is not a placed input",
    );
    support::expect_err_contains(
        root.commit(
            move |tx| async move { tx.settle_submission(write, answer()) },
            ctx(),
        )
        .await,
        "is not a placed input",
    );
    support::expect_err_contains(
        root.commit(
            |tx| async move {
                tx.settle_submission(
                    SubmissionId(999_999),
                    SubmissionSettlement::Unanswered {
                        reason: "x".into(),
                        detail: None,
                    },
                )
            },
            ctx(),
        )
        .await,
        "does not exist",
    );

    // A submission created earlier in the same commit settles; a second settlement leaves the first.
    let placed = harness
        .commit(
            move |tx| async move {
                let id = tx
                    .create_submission(SubmissionCreate {
                        conversation_id,
                        request_id: None,
                        kind: SubmissionKind::Input,
                        status: SubmissionStatus::Placed,
                        entry: Some(entry),
                        answer: None,
                        reason: None,
                        detail: None,
                    })
                    .await?
                    .id;
                tx.settle_submission(id, answer())?;
                tx.settle_submission(
                    id,
                    SubmissionSettlement::Unanswered {
                        reason: "late".into(),
                        detail: None,
                    },
                )?;
                Ok(id)
            },
            ctx(),
        )
        .await
        .unwrap();
    let record = harness
        .submission(placed, ctx())
        .await
        .unwrap()
        .unwrap()
        .status(ctx())
        .await
        .unwrap();
    assert_eq!(record.status, SubmissionStatus::Done);
    assert_eq!(record.entry, Some(entry));
    assert_eq!(record.answer, Some(entry));
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn appends_and_reads_typed_entries_through_tokens() {
    let counter = define_entry("app.counter").unwrap();
    let marker = define_entry("app.marker").unwrap();
    let setup = setup();
    let (harness, root) = open_chat(support::ControlledStorage::new(), &setup).await;
    let conversation_id = root.id;
    let counter_entry = {
        let counter = counter.clone();
        root.commit(
            move |tx| async move {
                let mut draft = counter.draft();
                draft.data = Some(json!({"n": 1}));
                tx.append_entry(conversation_id, draft).await
            },
            ctx(),
        )
        .await
        .unwrap()
    };
    assert_eq!(
        counter.data::<serde_json::Value>(&counter_entry).unwrap(),
        Some(json!({"n": 1}))
    );
    assert_eq!(counter_entry.conversation_id, root.id);
    assert_eq!(counter_entry.kind, "app.counter");
    let marker_entry = {
        let marker = marker.clone();
        root.commit(
            move |tx| async move { tx.append_entry(conversation_id, marker.draft()).await },
            ctx(),
        )
        .await
        .unwrap()
    };
    assert_eq!(marker_entry.kind, "app.marker");
    let id = counter_entry.id;
    let read = root
        .commit(move |tx| async move { tx.entry(id).await }, ctx())
        .await
        .unwrap();
    assert_eq!(counter.narrow(read.as_ref()), Some(&counter_entry));
    assert!(marker.narrow(read.as_ref()).is_none());
    let missing = root
        .commit(|tx| async move { tx.entry(EntryId(999_999)).await }, ctx())
        .await
        .unwrap();
    assert!(counter.narrow(missing.as_ref()).is_none());
    assert!(counter.is(Some(&counter_entry)));
    assert!(!assistant_entry().is(Some(&counter_entry)));
    assert_eq!(
        [user_entry().kind(), assistant_entry().kind()],
        ["pi.user", "pi.assistant"]
    );
    harness.close(ctx()).await.unwrap();
}
