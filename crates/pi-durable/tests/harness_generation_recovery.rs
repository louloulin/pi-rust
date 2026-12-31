//! Port of `test/harness-generation-recovery.test.ts` over file-backed SQLite storage (`open_sqlite_storage`); a
//! reopen is a fresh `open_with` over the same path. All seven TS cases are ported.
//!
//! Differences: the TS faux paces tokens (`tokensPerSecond`) and the "committed partial" case watches the live doc;
//! `RecModels` (in `harness_recovery_support`) emits a growing partial every 5 ms with `progress.partialIntervalMs = 0`
//! and the test polls the live snapshot for the last text it saw. The TS `createModels()` "empty" provider set is a
//! `RecModels` whose `get_model` answers nothing. The deferred cases overlap `harness_deferred` (which uses
//! `MemoryStorage::reopen`); they are repeated here over SQLite.

mod harness_recovery_support;
mod harness_support;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use harness_recovery_support::*;
use harness_support::*;
use pi_durable::harness::live::{live_doc, LiveState};
use pi_durable::harness::task::checkpoint_of;
use pi_durable::harness::{section, Extension, Harness, SubmissionDraft};
use pi_durable::ids::{SubmissionId, TaskId};
use pi_durable::types::SubmissionStatus;
use serde_json::{json, Value};

fn path() -> (tempfile::TempDir, std::path::PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("session.sqlite");
    (directory, file)
}

async fn live(harness: &Harness, root: &pi_durable::harness::Conversation) -> LiveState {
    harness
        .session()
        .snapshot_as::<LiveState>(live_doc(), root.id, ctx())
        .await
        .unwrap()
        .unwrap_or_default()
}

async fn run_task_id(harness: &Harness, root: &pi_durable::harness::Conversation) -> TaskId {
    live(harness, root).await.run.expect("run").task_id
}

async fn checkpoint(harness: &Harness, id: TaskId) -> Value {
    let record = harness.get_task(id, ctx()).await.unwrap().expect("task");
    checkpoint_of(&record).clone()
}

async fn settle(harness: &Harness, id: SubmissionId) -> pi_durable::types::SubmissionRecord {
    harness
        .submission(id, ctx())
        .await
        .unwrap()
        .expect("submission")
        .wait(ctx())
        .await
        .unwrap()
}

fn roles(request: &[Value]) -> Vec<String> {
    request
        .iter()
        .map(|message| message["role"].as_str().unwrap_or("").to_owned())
        .collect()
}

fn preamble(
    setup: &Setup,
    render: impl Fn(pi_chord::context::Context) -> futures::future::BoxFuture<'static, String>
        + Send
        + Sync
        + 'static,
) {
    let mut part = section("preamble", move |_, context| {
        let text = render(context);
        async move { Ok(Some(text.await)) }
    });
    part.tag = Some(false);
    install(
        &setup.registry,
        Extension::new("preamble").with_section(part),
    );
}

fn set_stream(setup: &Setup, value: Value) {
    setup.settings.lock().stream = Some(value.as_object().unwrap().clone());
}

#[tokio::test]
async fn reruns_preparation_interrupted_before_its_commit() {
    let (_directory, file) = path();
    let setup = setup();
    let reached = Arc::new(tokio::sync::Notify::new());
    let block = Arc::new(std::sync::atomic::AtomicBool::new(true));
    {
        let (reached, block) = (reached.clone(), block.clone());
        preamble(&setup, move |context| {
            let (reached, block) = (reached.clone(), block.clone());
            Box::pin(async move {
                if block.swap(false, Ordering::SeqCst) {
                    reached.notify_one();
                    context.abort_signal().expect("signal").wait().await;
                }
                "p".to_owned()
            })
        });
    }
    setup.faux.respond([assistant("answer")]);
    let models = RecModels::new(setup.faux.clone());
    let (harness, root) = open_with(sqlite(&file).await, models.clone(), &setup, None).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap()
        .id;
    reached.notified().await;
    let task = run_task_id(&harness, &root).await;
    harness.close(ctx()).await.unwrap();

    let (harness, root) = open_with(sqlite(&file).await, models, &setup, None).await;
    assert_eq!(
        checkpoint(&harness, task).await,
        json!({"phase": "prepare", "attempt": 1})
    );
    harness.resume().unwrap();
    assert_eq!(settle(&harness, id).await.status, SubmissionStatus::Done);
    assert_eq!(
        kinds(&all_entries(&root).await),
        ["pi.user", "pi.system", "pi.assistant"]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn resends_a_request_interrupted_before_any_partial_without_repeating_preparation() {
    let (_directory, file) = path();
    let setup = setup();
    preamble(&setup, |_| Box::pin(async { "p".to_owned() }));
    let reached = Arc::new(tokio::sync::Notify::new());
    setup.faux.push(Step::Hang(reached.clone()));
    setup.faux.respond([assistant("answer")]);
    let models = RecModels::new(setup.faux.clone());
    let (harness, root) = open_with(sqlite(&file).await, models.clone(), &setup, None).await;
    set_stream(&setup, json!({"timeoutMs": 1234}));
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap()
        .id;
    reached.notified().await;
    let task = run_task_id(&harness, &root).await;
    harness.close(ctx()).await.unwrap();

    let (harness, root) = open_with(sqlite(&file).await, models.clone(), &setup, None).await;
    let stored = checkpoint(&harness, task).await;
    assert_eq!(stored["phase"], "request");
    assert_eq!(stored["attempt"], 1);
    assert_eq!(stored["thinkingLevel"], "off");
    assert_eq!(stored["streamOptions"]["timeoutMs"], 1234);
    // The resend uses the pinned request, not options changed after preparation.
    set_stream(&setup, json!({"timeoutMs": 999}));
    assert_eq!(
        live(&harness, &root)
            .await
            .generation
            .expect("generation")
            .attempt,
        1
    );
    harness.resume().unwrap();
    assert_eq!(settle(&harness, id).await.status, SubmissionStatus::Done);
    let requests = setup.faux.requests();
    // The first request hung; the second is the resend of the same messages.
    assert_eq!(
        requests
            .iter()
            .map(|request| roles(request))
            .collect::<Vec<_>>(),
        [["system", "user"], ["system", "user"]]
    );
    assert_eq!(
        *models.timeouts.lock(),
        [Some(json!(1234)), Some(json!(1234))]
    );
    assert_eq!(
        kinds(&all_entries(&root).await),
        ["pi.user", "pi.system", "pi.assistant"]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn converts_a_committed_partial_into_an_aborted_entry_and_resends_the_same_messages() {
    let (_directory, file) = path();
    let slow = setup();
    slow.settings.lock().progress.partial_interval_ms = Some(0);
    let models = RecModels::new(slow.faux.clone());
    models.slow.store(true, Ordering::SeqCst);
    let (harness, root) = open_with(sqlite(&file).await, models, &slow, None).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap()
        .id;
    let watched = wait_value(|| async {
        live(&harness, &root)
            .await
            .generation
            .and_then(|generation| generation.message)
            .map(|message| text_of(&message))
    })
    .await;
    harness.close(ctx()).await.unwrap();

    let setup = setup();
    setup.faux.respond([assistant("answer")]);
    let (harness, root) = open_with(
        sqlite(&file).await,
        RecModels::new(setup.faux.clone()),
        &setup,
        None,
    )
    .await;
    let stored = live(&harness, &root).await;
    let partial = text_of(
        &stored
            .generation
            .expect("generation")
            .message
            .expect("message"),
    );
    // Everything observers saw before the crash is durable.
    assert!(partial.starts_with(&watched), "{partial} / {watched}");
    harness.resume().unwrap();
    assert_eq!(settle(&harness, id).await.status, SubmissionStatus::Done);
    assert_eq!(
        setup
            .faux
            .requests()
            .iter()
            .map(|request| roles(request))
            .collect::<Vec<_>>(),
        [["user"]]
    );
    let entries = all_entries(&root).await;
    assert_eq!(kinds(&entries), ["pi.user", "pi.assistant", "pi.assistant"]);
    let converted = &entries[1].model.as_ref().unwrap()[0];
    assert_eq!(converted["stopReason"], "aborted");
    assert_eq!(text_of(converted), partial);
    assert_eq!(live(&harness, &root).await, LiveState::default());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn resumes_a_retry_backoff_after_reopen() {
    let (_directory, file) = path();
    let setup = setup();
    let now = Arc::new(AtomicU64::new(1_000));
    setup.faux.respond([
        error_message("503 Service Unavailable"),
        assistant("recovered"),
    ]);
    let models = RecModels::new(setup.faux.clone());
    let (harness, root) = open_with(
        sqlite(&file).await,
        models.clone(),
        &setup,
        Some(now.clone()),
    )
    .await;
    harness.resume().unwrap();
    {
        let mut settings = setup.settings.lock();
        settings.retry.enabled = Some(true);
        settings.retry.max_retries = Some(2);
        settings.retry.base_delay_ms = Some(60_000);
    }
    let id = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap()
        .id;
    wait_for(|| async {
        live(&harness, &root)
            .await
            .generation
            .is_some_and(|generation| generation.retry.is_some())
    })
    .await;
    let task = run_task_id(&harness, &root).await;
    harness.close(ctx()).await.unwrap();

    let (harness, root) = open_with(sqlite(&file).await, models, &setup, Some(now.clone())).await;
    assert_eq!(
        checkpoint(&harness, task).await,
        json!({"phase": "retry", "attempt": 1, "until": 61_000})
    );
    assert_eq!(
        serde_json::to_value(live(&harness, &root).await).unwrap(),
        json!({
            "run": {"taskId": task, "inputs": [id]},
            "generation": {"attempt": 1, "retry": {"at": 61_000, "error": "503 Service Unavailable"}}
        })
    );
    now.store(61_000, Ordering::SeqCst);
    harness.resume().unwrap();
    assert_eq!(settle(&harness, id).await.status, SubmissionStatus::Done);
    assert_eq!(
        kinds(&all_entries(&root).await),
        ["pi.user", "pi.assistant", "pi.assistant"]
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn resumes_polling_a_deferred_response_after_reopen() {
    let (_directory, file) = path();
    let setup = setup();
    let now = Arc::new(AtomicU64::new(1_000));
    let models = RecModels::new(setup.faux.clone());
    *models.deferred_answer.lock() = Some(assistant("deferred answer"));
    let (harness, root) = open_with(
        sqlite(&file).await,
        models.clone(),
        &setup,
        Some(now.clone()),
    )
    .await;
    harness.resume().unwrap();
    set_stream(&setup, json!({"deferred": true}));
    let id = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap()
        .id;
    wait_for(|| async {
        live(&harness, &root)
            .await
            .generation
            .is_some_and(|generation| generation.deferred.is_some())
    })
    .await;
    let task = run_task_id(&harness, &root).await;
    harness.close(ctx()).await.unwrap();

    let (harness, root) = open_with(
        sqlite(&file).await,
        models.clone(),
        &setup,
        Some(now.clone()),
    )
    .await;
    let stored = checkpoint(&harness, task).await;
    assert_eq!(
        (
            stored["phase"].as_str(),
            stored["attempt"].as_u64(),
            stored["pollAt"].as_u64()
        ),
        (Some("poll"), Some(1), Some(61_000))
    );
    now.store(61_000, Ordering::SeqCst);
    harness.resume().unwrap();
    let settled = settle(&harness, id).await;
    assert_eq!(settled.status, SubmissionStatus::Done);
    let answer = all_entries(&root)
        .await
        .into_iter()
        .find(|entry| Some(entry.id) == settled.answer)
        .expect("answer entry");
    assert_eq!(text_of(&answer.model.unwrap()[0]), "deferred answer");
    assert_eq!(models.fetches.load(Ordering::SeqCst), 1);
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_no_model_when_the_pinned_model_is_gone_after_reopen_in_request_and_in_poll() {
    let (_directory, file) = path();
    let setup = setup();
    let reached = Arc::new(tokio::sync::Notify::new());
    setup.faux.push(Step::Hang(reached.clone()));
    let models = RecModels::new(setup.faux.clone());
    *models.deferred_answer.lock() = Some(assistant("deferred"));
    let (harness, root) = open_with(sqlite(&file).await, models.clone(), &setup, None).await;
    harness.resume().unwrap();
    let requesting = root
        .submit(SubmissionDraft::input("one"), ctx())
        .await
        .unwrap()
        .id;
    reached.notified().await;
    harness.close(ctx()).await.unwrap();

    // Reopened without the faux provider: the request's pinned model is unknown.
    let empty = RecModels::new(setup.faux.clone());
    empty.known.store(false, Ordering::SeqCst);
    let (harness, _) = open_with(sqlite(&file).await, empty.clone(), &setup, None).await;
    harness.resume().unwrap();
    let record = settle(&harness, requesting).await;
    assert_eq!(
        (record.status, record.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("no_model"))
    );
    harness.close(ctx()).await.unwrap();

    let (harness, root) = open_with(sqlite(&file).await, models.clone(), &setup, None).await;
    set_stream(&setup, json!({"deferred": true}));
    harness.resume().unwrap();
    let polling = root
        .submit(SubmissionDraft::input("two"), ctx())
        .await
        .unwrap()
        .id;
    wait_for(|| async {
        live(&harness, &root)
            .await
            .generation
            .is_some_and(|generation| generation.deferred.is_some())
    })
    .await;
    harness.close(ctx()).await.unwrap();

    let (harness, _) = open_with(sqlite(&file).await, empty, &setup, None).await;
    harness.resume().unwrap();
    let record = settle(&harness, polling).await;
    assert_eq!(
        (record.status, record.reason.as_deref()),
        (SubmissionStatus::Unanswered, Some("no_model"))
    );
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn runs_a_print_style_turn_and_reads_the_durable_answer_after_reopen() {
    let (_directory, file) = path();
    let setup = setup();
    preamble(&setup, |_| Box::pin(async { "You are terse.".to_owned() }));
    setup.faux.respond([assistant("42")]);
    let models = RecModels::new(setup.faux.clone());
    let (harness, root) = open_with(sqlite(&file).await, models.clone(), &setup, None).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("answer?"), ctx())
        .await
        .unwrap();
    let settled = submission.wait(ctx()).await.unwrap();
    assert_eq!(settled.status, SubmissionStatus::Done);
    let answer = all_entries(&root)
        .await
        .into_iter()
        .find(|entry| Some(entry.id) == settled.answer)
        .expect("answer");
    assert_eq!(text_of(&answer.model.as_ref().unwrap()[0]), "42");
    harness.close(ctx()).await.unwrap();

    let (harness, root) = open_with(sqlite(&file).await, models, &setup, None).await;
    let again = harness
        .submission(submission.id, ctx())
        .await
        .unwrap()
        .unwrap()
        .status(ctx())
        .await
        .unwrap();
    assert_eq!(again, settled);
    let stored = all_entries(&root)
        .await
        .into_iter()
        .find(|entry| Some(entry.id) == settled.answer)
        .expect("answer");
    assert_eq!(stored, answer);
    harness.close(ctx()).await.unwrap();
}
