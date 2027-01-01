//! Port of the deferred-response cases of `test/harness-generation.test.ts` and
//! `test/harness-generation-recovery.test.ts`: the generation `poll` phase over `HarnessModels::fetch_deferred` and
//! `cancel_deferred`.
//!
//! The TypeScript faux provider simulates deferred responses (`pendingFetches`, `pollAfterMs`); here `DeferredModels`
//! does the same on top of the scripted `Faux`. Not ported: "commits no partial for a response that turns deferred after
//! an empty start event" (the Rust model layer reports a partial only with content, nothing to suppress), and the
//! SQLite variants run over a reopened `MemoryStorage`.

mod harness_support;

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use harness_support::*;
use parking_lot::Mutex;
use pi_chord::context::AbortSignal;
use pi_durable::harness::live::{live_doc, LiveState};
use pi_durable::harness::models::PartialSink;
use pi_durable::harness::{
    AgentChange, Change, Harness, HarnessModels, HarnessOptions, HarnessSettings, ModelInfo,
    ModelRef, Models, PartialRetryPolicy, StreamOptions, SubmissionDraft,
};
use pi_durable::storage::MemoryStorage;
use pi_durable::types::SubmissionRecord;
use pi_durable::{Error, Result};
use serde_json::{json, Value};

/// A model layer that answers requests with `deferred` while the stream options ask for it: the handle's id counts
/// fetches, the first `pending_fetches` fetches answer deferred again, and the next returns `answer`.
struct DeferredModels {
    faux: Arc<Faux>,
    pending_fetches: usize,
    poll_after_ms: u64,
    answer: Value,
    fetches: AtomicUsize,
    cancelled: Mutex<Vec<Value>>,
    fail_cancel: bool,
    known: bool,
}

impl DeferredModels {
    fn new(pending_fetches: usize, poll_after_ms: u64, answer: Value) -> Arc<DeferredModels> {
        Arc::new(DeferredModels {
            faux: Faux::new(),
            pending_fetches,
            poll_after_ms,
            answer,
            fetches: AtomicUsize::new(0),
            cancelled: Mutex::new(Vec::new()),
            fail_cancel: false,
            known: true,
        })
    }

    fn deferred_message(&self) -> Value {
        let mut message = assistant_with("", &[], "deferred");
        message["content"] = json!([]);
        message["deferred"] = json!({
            "provider": "faux", "modelId": "faux", "api": "faux", "id": "handle-1", "pollAfterMs": self.poll_after_ms,
        });
        message
    }
}

#[async_trait]
impl HarnessModels for DeferredModels {
    fn get_model(&self, provider: &str, model_id: &str) -> Option<ModelInfo> {
        if self.known {
            self.faux.get_model(provider, model_id)
        } else {
            None
        }
    }

    async fn stream(
        &self,
        model: &ModelInfo,
        messages: &[Value],
        options: &StreamOptions,
        on_partial: PartialSink<'_>,
    ) -> Result<Value> {
        if options.extra.get("deferred") == Some(&json!(true)) {
            return Ok(self.deferred_message());
        }
        self.faux.stream(model, messages, options, on_partial).await
    }

    async fn fetch_deferred(
        &self,
        _model: &ModelInfo,
        _handle: &Value,
        _signal: Option<AbortSignal>,
    ) -> Result<Value> {
        let count = self.fetches.fetch_add(1, Ordering::SeqCst) + 1;
        if count <= self.pending_fetches {
            Ok(self.deferred_message())
        } else {
            Ok(self.answer.clone())
        }
    }

    async fn cancel_deferred(
        &self,
        _model: &ModelInfo,
        handle: &Value,
        _signal: Option<AbortSignal>,
    ) -> Result<()> {
        self.cancelled.lock().push(handle.clone());
        if self.fail_cancel {
            return Err(Error::msg("cancel failed"));
        }
        Ok(())
    }
}

struct Open {
    harness: Harness,
    reports: Arc<Mutex<Vec<String>>>,
}

async fn open_with(
    storage: Arc<MemoryStorage>,
    models: Arc<DeferredModels>,
    now: Option<Arc<AtomicU64>>,
) -> Open {
    let settings = HarnessSettings {
        stream: Some(json!({"deferred": true}).as_object().unwrap().clone()),
        retry: PartialRetryPolicy {
            enabled: Some(true),
            max_retries: Some(2),
            base_delay_ms: Some(1),
            max_agent_delay_ms: None,
        },
        ..Default::default()
    };
    let reports: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = reports.clone();
    let models: Models = models;
    let mut options = HarnessOptions::new(models, pi_durable::harness::Registry::new());
    options.settings = Some(Arc::new(move || settings.clone()));
    options.on_report = Some(Arc::new(move |error: &Error| {
        sink.lock().push(error.to_string())
    }));
    if let Some(now) = now {
        options.now = Some(Arc::new(move || now.load(Ordering::SeqCst)));
    }
    let harness = Harness::open(storage, options, ctx()).await.unwrap();
    Open { harness, reports }
}

async fn root_of(harness: &Harness) -> pi_durable::harness::Conversation {
    harness
        .root(
            Some(AgentChange {
                model: Change::Set(ModelRef::new("faux", "faux")),
                ..Default::default()
            }),
            ctx(),
        )
        .await
        .unwrap()
}

async fn live(harness: &Harness, root: &pi_durable::harness::Conversation) -> LiveState {
    harness
        .session()
        .snapshot_as::<LiveState>(live_doc(), root.id, ctx())
        .await
        .unwrap()
        .unwrap_or_default()
}

async fn wait_deferred(harness: &Harness, root: &pi_durable::harness::Conversation) {
    wait_for(|| async {
        live(harness, root)
            .await
            .generation
            .is_some_and(|generation| generation.deferred.is_some())
    })
    .await;
}

async fn settled(submission: &pi_durable::harness::Submission) -> SubmissionRecord {
    submission.wait(ctx()).await.unwrap()
}

#[tokio::test]
async fn polls_a_deferred_response_until_it_is_ready() {
    let models = DeferredModels::new(1, 1, assistant("deferred answer"));
    let Open { harness, .. } =
        open_with(Arc::new(MemoryStorage::new()), models.clone(), None).await;
    let root = root_of(&harness).await;
    let poll_times: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let poll_times = poll_times.clone();
        let _ = harness.session().subscribe_commits(move |publication, _| {
            for change in &publication.changes {
                if let pi_durable::types::CommitChange::Document(
                    pi_durable::types::DocumentCommitChange::Document {
                        record,
                        value: Some(value),
                        ..
                    },
                ) = change
                {
                    if record.kind == "pi.live" {
                        if let Some(at) = value["generation"]["deferred"]["pollAt"].as_u64() {
                            poll_times.lock().push(at);
                        }
                    }
                }
            }
        });
    }
    harness.resume().unwrap();
    let record = settled(
        &root
            .submit(SubmissionDraft::input("hi"), ctx())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(format!("{:?}", record.status), "Done");
    assert_eq!(models.fetches.load(Ordering::SeqCst), 2);
    let times = poll_times.lock().clone();
    assert_eq!(times.len(), 2, "{times:?}");
    assert!(times[1] > times[0]);
    let answer = all_entries(&root).await.into_iter().last().unwrap();
    assert_eq!(text_of(&answer.model.unwrap()[0]), "deferred answer");
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn cancels_a_deferred_response_when_aborted_during_polling() {
    let models = DeferredModels::new(100, 60_000, assistant("never"));
    let Open { harness, .. } =
        open_with(Arc::new(MemoryStorage::new()), models.clone(), None).await;
    let root = root_of(&harness).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap();
    wait_deferred(&harness, &root).await;
    let task = live(&harness, &root).await.run.unwrap().task_id;
    harness.abort_task(task, ctx()).await.unwrap();
    let record = settled(&submission).await;
    assert_eq!(record.reason.as_deref(), Some("aborted"));
    assert_eq!(models.cancelled.lock().len(), 1);
    assert_eq!(live(&harness, &root).await, LiveState::default());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn reports_a_failed_deferred_cancellation_and_still_ends_the_run_aborted() {
    let mut inner = DeferredModels::new(100, 60_000, assistant("never"));
    Arc::get_mut(&mut inner).unwrap().fail_cancel = true;
    let Open { harness, reports } = open_with(Arc::new(MemoryStorage::new()), inner, None).await;
    let root = root_of(&harness).await;
    harness.resume().unwrap();
    let submission = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap();
    wait_deferred(&harness, &root).await;
    let task = live(&harness, &root).await.run.unwrap().task_id;
    harness.abort_task(task, ctx()).await.unwrap();
    assert_eq!(
        settled(&submission).await.reason.as_deref(),
        Some("aborted")
    );
    assert!(reports
        .lock()
        .iter()
        .any(|report| report.contains("cancel failed")));
    assert_eq!(live(&harness, &root).await, LiveState::default());
    harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn resumes_polling_a_deferred_response_after_reopen() {
    let storage = Arc::new(MemoryStorage::new());
    let now = Arc::new(AtomicU64::new(1_000));
    let models = DeferredModels::new(0, 60_000, assistant("deferred answer"));
    let first = open_with(storage.clone(), models.clone(), Some(now.clone())).await;
    let root = root_of(&first.harness).await;
    first.harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("hi"), ctx())
        .await
        .unwrap()
        .id;
    wait_deferred(&first.harness, &root).await;
    let task = live(&first.harness, &root).await.run.unwrap().task_id;
    first.harness.close(ctx()).await.unwrap();

    storage.reopen();
    let reopened = open_with(storage.clone(), models.clone(), Some(now.clone())).await;
    let record = reopened
        .harness
        .get_task(task, ctx())
        .await
        .unwrap()
        .unwrap();
    let checkpoint = pi_durable::harness::task::checkpoint_of(&record);
    assert_eq!(checkpoint["phase"], "poll");
    assert_eq!(checkpoint["attempt"], 1);
    assert_eq!(checkpoint["pollAt"], 61_000);
    now.store(61_000, Ordering::SeqCst);
    reopened.harness.resume().unwrap();
    let submission = reopened
        .harness
        .submission(id, ctx())
        .await
        .unwrap()
        .unwrap();
    let done = settled(&submission).await;
    assert_eq!(format!("{:?}", done.status), "Done");
    assert_eq!(models.fetches.load(Ordering::SeqCst), 1);
    reopened.harness.close(ctx()).await.unwrap();
}

#[tokio::test]
async fn fails_no_model_when_the_pinned_model_is_gone_after_reopen_in_poll() {
    let storage = Arc::new(MemoryStorage::new());
    let models = DeferredModels::new(100, 60_000, assistant("never"));
    let first = open_with(storage.clone(), models.clone(), None).await;
    let root = root_of(&first.harness).await;
    first.harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("two"), ctx())
        .await
        .unwrap()
        .id;
    wait_deferred(&first.harness, &root).await;
    first.harness.close(ctx()).await.unwrap();

    storage.reopen();
    let mut gone = DeferredModels::new(100, 60_000, assistant("never"));
    Arc::get_mut(&mut gone).unwrap().known = false;
    let reopened = open_with(storage.clone(), gone, None).await;
    reopened.harness.resume().unwrap();
    let submission = reopened
        .harness
        .submission(id, ctx())
        .await
        .unwrap()
        .unwrap();
    let record = tokio::time::timeout(Duration::from_secs(5), settled(&submission))
        .await
        .unwrap();
    assert_eq!(record.reason.as_deref(), Some("no_model"));
    reopened.harness.close(ctx()).await.unwrap();
}
