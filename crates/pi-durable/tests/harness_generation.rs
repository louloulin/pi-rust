//! Port of `test/harness-generation.test.ts` (without deferred responses) and `test/harness-submissions.test.ts`.

mod harness_support;

use harness_support::*;
use pi_durable::harness::live::{live_doc, LiveState};
use pi_durable::harness::{section, AbortResult, Extension, SubmissionDraft};
use pi_durable::storage::MemoryStorage;
use pi_durable::types::{SubmissionStatus, TaskOutcome, TaskQuery, TaskState};
use serde_json::{json, Value};
use std::sync::Arc;

async fn live(
    harness: &pi_durable::harness::Harness,
    conversation: &pi_durable::harness::Conversation,
) -> LiveState {
    harness
        .session()
        .snapshot_as::<LiveState>(live_doc(), conversation.id, ctx())
        .await
        .expect("live")
        .unwrap_or_default()
}

fn preamble() -> Extension {
    let mut extension = Extension::new("preamble");
    let mut part = section("preamble", |_, _| async {
        Ok(Some("You are helpful.".to_owned()))
    });
    part.tag = Some(false);
    extension = extension.with_section(part);
    extension
}

#[tokio::test]
async fn answers_an_input_and_settles_its_submission() {
    let setup = setup();
    install(&setup.registry, preamble());
    setup.faux.respond([assistant("Hello there")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap();
    let settled = submission.wait(ctx()).await.unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    let entries = all_entries(&root).await;
    assert_eq!(kinds(&entries), ["pi.user", "pi.system", "pi.assistant"]);
    assert_eq!(Some(entries[0].id), settled.entry);
    assert_eq!(Some(entries[2].id), settled.answer);
    assert_eq!(
        text_of(&entries[2].model.as_ref().unwrap()[0]),
        "Hello there"
    );
    let system = &entries[1].model.as_ref().unwrap()[0];
    assert_eq!(system["sections"], json!({"preamble": "You are helpful."}));
    assert_eq!(live(&harness, &root).await, LiveState::default());
    let tasks = harness
        .commit(
            {
                let id = root.id;
                move |tx| async move {
                    tx.scan_tasks(
                        &TaskQuery {
                            conversation_id: Some(id),
                            ..Default::default()
                        },
                        10,
                        None,
                    )
                    .await
                }
            },
            ctx(),
        )
        .await
        .unwrap();
    let task = &tasks.items[0];
    assert_eq!(task.kind, "pi.generation");
    // Entries written by the generation are attributed to it; the admitted user entry is not task work.
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.by_task_id)
            .collect::<Vec<_>>(),
        [None, Some(task.id), Some(task.id)]
    );
    assert_eq!(
        task.state,
        TaskState::Terminal {
            outcome: TaskOutcome::Completed {
                result: json!({"entryId": settled.answer})
            }
        }
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_with_no_model_when_none_is_configured_or_the_model_is_unknown() {
    let setup = setup();
    let (harness, root) = open_chat(memory(), &setup).await;
    let plain = harness
        .create_conversation(
            pi_durable::harness::ConversationCreateOptions::new(
                pi_durable::types::ConversationOwnership::Ownerless,
            ),
            ctx(),
        )
        .await
        .unwrap();
    harness.resume().unwrap();
    let unset = plain
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(
        (unset.status, unset.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("no_model"))
    );

    root.configure(
        pi_durable::harness::AgentChange {
            model: pi_durable::harness::Change::Set(pi_durable::harness::ModelRef::new(
                "faux", "missing",
            )),
            ..Default::default()
        },
        ctx(),
    )
    .await
    .unwrap();
    let unknown = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(
        (unknown.status, unknown.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("no_model"))
    );
    assert!(unknown.entry.is_some());
    assert_eq!(kinds(&all_entries(&root).await), ["pi.user"]);
    assert_eq!(live(&harness, &root).await, LiveState::default());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn retries_a_retryable_error_after_a_durable_backoff_and_then_answers() {
    let setup = setup();
    setup.faux.respond([
        error_message("503 Service Unavailable"),
        assistant("recovered"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let settled = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    let entries = all_entries(&root).await;
    assert_eq!(kinds(&entries), ["pi.user", "pi.assistant", "pi.assistant"]);
    assert_eq!(entries[1].model.as_ref().unwrap()[0]["stopReason"], "error");
    assert_eq!(setup.faux.calls(), 2);
    assert_eq!(live(&harness, &root).await, LiveState::default());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_with_model_error_once_retries_are_exhausted() {
    let setup = setup();
    setup.settings.lock().retry.max_retries = Some(1);
    setup.faux.respond([
        error_message("503 Service Unavailable"),
        error_message("503 Service Unavailable"),
        assistant("never"),
    ]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let settled = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("model_error"))
    );
    assert_eq!(
        settled.detail,
        Some(Value::String("503 Service Unavailable".into()))
    );
    assert_eq!(
        kinds(&all_entries(&root).await),
        ["pi.user", "pi.assistant", "pi.assistant"]
    );
    assert_eq!(setup.faux.pending(), 1);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_a_retryable_error_without_retrying_when_the_policy_is_disabled() {
    let setup = setup();
    setup.settings.lock().retry.enabled = Some(false);
    setup
        .faux
        .respond([error_message("503 Service Unavailable"), assistant("never")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let settled = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.reason.as_deref(), Some("model_error"));
    assert_eq!(setup.faux.calls(), 1);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_a_non_retryable_error_without_retrying() {
    let setup = setup();
    setup
        .faux
        .respond([error_message("Invalid request"), assistant("never")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let settled = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(
        settled.detail,
        Some(Value::String("Invalid request".into()))
    );
    assert_eq!(setup.faux.calls(), 1);
    let id = root.id;
    let tasks = harness
        .commit(
            move |tx| async move {
                tx.scan_tasks(
                    &TaskQuery {
                        conversation_id: Some(id),
                        ..Default::default()
                    },
                    10,
                    None,
                )
                .await
            },
            ctx(),
        )
        .await
        .unwrap();
    match &tasks.items[0].state {
        TaskState::Terminal {
            outcome: TaskOutcome::Failed { error, .. },
        } => {
            assert_eq!(error.message, "Invalid request");
            assert_eq!(error.detail, Some(json!({"reason": "model_error"})));
        }
        other => panic!("unexpected state {other:?}"),
    }
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reports_section_wrapper_failures_while_preparing() {
    let setup = setup();
    install(
        &setup.registry,
        Extension::new("cwd").with_section(section("cwd", |_, _| async {
            Ok(Some("/repo".to_owned()))
        })),
    );
    install(
        &setup.registry,
        Extension::new("broken").with_wrap(pi_durable::harness::wrap_section("cwd", |_| {
            Err("wrapper failed".to_owned())
        })),
    );
    setup.faux.respond([assistant("ok")]);
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let settled = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    assert!(setup
        .reports
        .lock()
        .iter()
        .any(|report| report.contains("wrapper failed")));
    // The failed section is absent, so nothing was rendered.
    assert_eq!(
        kinds(&all_entries(&root).await),
        ["pi.user", "pi.assistant"]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn converts_the_committed_partial_when_aborted_during_streaming() {
    let setup = setup();
    let reached = Arc::new(tokio::sync::Notify::new());
    setup.faux.push(Step::PartialThenHang(
        "partial text".into(),
        reached.clone(),
    ));
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap();
    reached.notified().await;
    let task_id =
        wait_value(|| async { live(&harness, &root).await.run.map(|run| run.task_id) }).await;
    assert_eq!(
        harness.abort_task(task_id, ctx()).await.unwrap(),
        pi_durable::harness::scheduler::AbortTaskResult::Marked
    );
    let settled = submission.wait(ctx()).await.unwrap();
    assert_eq!(
        (settled.status, settled.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("aborted"))
    );
    let entries = all_entries(&root).await;
    assert_eq!(kinds(&entries), ["pi.user", "pi.assistant"]);
    assert_eq!(
        entries[1].model.as_ref().unwrap()[0]["stopReason"],
        "aborted"
    );
    assert_eq!(live(&harness, &root).await, LiveState::default());
    let task = harness.wait_for_task(task_id, ctx()).await.unwrap();
    assert!(matches!(
        task.state,
        TaskState::Terminal {
            outcome: TaskOutcome::Aborted { .. }
        }
    ));
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn deduplicates_a_request_id_and_withdraws_a_queued_submission() {
    let setup = setup();
    let reached = Arc::new(tokio::sync::Notify::new());
    setup.faux.push(Step::Hang(reached.clone()));
    let (harness, root) = open_chat(memory(), &setup).await;
    harness.resume().unwrap();
    let first = root
        .submit(SubmissionDraft::input("one").with_request_id("r1"), ctx())
        .await
        .unwrap();
    let again = root
        .submit(SubmissionDraft::input("one").with_request_id("r1"), ctx())
        .await
        .unwrap();
    assert_eq!(first.id, again.id);
    reached.notified().await;
    // The run is busy: this input queues as a follow-up and can be withdrawn.
    let queued = root
        .submit(SubmissionDraft::input("two"), ctx())
        .await
        .unwrap();
    assert_eq!(
        queued.status(ctx()).await.unwrap().status,
        SubmissionStatus::Queued
    );
    assert_eq!(queued.abort(ctx()).await.unwrap(), AbortResult::Aborted);
    assert_eq!(queued.abort(ctx()).await.unwrap(), AbortResult::Settled);
    let settled = queued.wait(ctx()).await.unwrap();
    assert_eq!(settled.reason.as_deref(), Some("aborted"));
    assert_eq!(
        first.abort(ctx()).await.unwrap(),
        AbortResult::AlreadyPlaced
    );
    root.abort(ctx(), Default::default()).await.unwrap();
    let ended = first.wait(ctx()).await.unwrap();
    assert_eq!(ended.status, SubmissionStatus::Unanswered);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reopening_storage_keeps_the_conversation() {
    let setup = setup();
    setup.faux.respond([assistant("first")]);
    let storage = Arc::new(MemoryStorage::new());
    let (harness, root) = open_chat(storage.clone(), &setup).await;
    harness.resume().unwrap();
    root.submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    harness.close(ctx()).await.unwrap();
    storage.reopen();
    let reopened = open(storage.clone(), &setup).await;
    let again = reopened.root(None, ctx()).await.unwrap();
    assert_eq!(again.id, root.id);
    assert_eq!(
        kinds(&all_entries(&again).await),
        ["pi.user", "pi.assistant"]
    );
    reopened.close(ctx()).await.unwrap();
}
