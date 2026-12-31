//! Support of `harness_generation_recovery`: a model layer over the scripted `Faux` that records request options,
//! simulates deferred responses and slow partials, can forget its models, plus file-backed Harness open helpers.
#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use pi_chord::context::AbortSignal;
use pi_durable::harness::models::PartialSink;
use pi_durable::harness::{
    AgentChange, Change, Conversation, Harness, HarnessModels, HarnessOptions, ModelInfo, ModelRef,
    Models, StreamOptions,
};
use pi_durable::storage::sqlite::{open_sqlite_storage, NodeSqliteStorageOptions};
use pi_durable::types::Storage;
use pi_durable::{Error, Result};
use serde_json::{json, Value};

use crate::harness_support::{assistant_with, ctx, Faux, Setup};

pub struct RecModels {
    pub faux: Arc<Faux>,
    /// `stream.timeoutMs` of every request, in order.
    pub timeouts: Mutex<Vec<Option<Value>>>,
    /// Emit a growing partial every 5 ms until aborted instead of consulting the script.
    pub slow: AtomicBool,
    /// `get_model` answers `None` when false.
    pub known: AtomicBool,
    pub deferred_answer: Mutex<Option<Value>>,
    pub poll_after_ms: u64,
    pub fetches: AtomicUsize,
}

impl RecModels {
    pub fn new(faux: Arc<Faux>) -> Arc<RecModels> {
        Arc::new(RecModels {
            faux,
            timeouts: Mutex::new(Vec::new()),
            slow: AtomicBool::new(false),
            known: AtomicBool::new(true),
            deferred_answer: Mutex::new(None),
            poll_after_ms: 60_000,
            fetches: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl HarnessModels for RecModels {
    fn get_model(&self, provider: &str, model_id: &str) -> Option<ModelInfo> {
        if self.known.load(Ordering::SeqCst) {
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
            let mut message = assistant_with("", &[], "deferred");
            message["content"] = json!([]);
            message["deferred"] = json!({"provider": "faux", "modelId": "faux", "api": "faux", "id": "h", "pollAfterMs": self.poll_after_ms});
            return Ok(message);
        }
        if self.slow.load(Ordering::SeqCst) {
            let mut text = String::new();
            loop {
                text.push('z');
                on_partial(&assistant_with(&text, &[], "stop"));
                let aborted = match &options.signal {
                    Some(signal) => {
                        tokio::time::timeout(std::time::Duration::from_millis(5), signal.wait())
                            .await
                            .is_ok()
                    }
                    None => {
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                        false
                    }
                };
                if aborted {
                    let mut message = assistant_with(&text, &[], "aborted");
                    message["errorMessage"] = json!("Request was aborted");
                    return Ok(message);
                }
            }
        }
        self.timeouts
            .lock()
            .push(options.extra.get("timeoutMs").cloned());
        self.faux.stream(model, messages, options, on_partial).await
    }

    async fn fetch_deferred(
        &self,
        _model: &ModelInfo,
        _handle: &Value,
        _signal: Option<AbortSignal>,
    ) -> Result<Value> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        Ok(self
            .deferred_answer
            .lock()
            .clone()
            .expect("deferred answer"))
    }

    async fn cancel_deferred(
        &self,
        _model: &ModelInfo,
        _handle: &Value,
        _signal: Option<AbortSignal>,
    ) -> Result<()> {
        Ok(())
    }
}

pub async fn sqlite(path: &std::path::Path) -> Arc<dyn Storage> {
    Arc::new(
        open_sqlite_storage(path, NodeSqliteStorageOptions::default())
            .await
            .expect("open sqlite"),
    )
}

/// Open a Harness over `storage` with `models` and the setup's settings; `now` overrides the clock.
pub async fn open_with(
    storage: Arc<dyn Storage>,
    models: Arc<RecModels>,
    setup: &Setup,
    now: Option<Arc<AtomicU64>>,
) -> (Harness, Conversation) {
    let models: Models = models;
    let settings = setup.settings.clone();
    let reports = setup.reports.clone();
    let mut options = HarnessOptions::new(models, setup.registry.clone());
    options.settings = Some(Arc::new(move || settings.lock().clone()));
    options.on_report = Some(Arc::new(move |error: &Error| {
        reports.lock().push(error.to_string())
    }));
    if let Some(now) = now {
        options.now = Some(Arc::new(move || now.load(Ordering::SeqCst)));
    }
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
