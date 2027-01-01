//! Port of `test/harness-support.ts` and `test/chat-support.ts`: a scripted model layer (the Rust pi-ai faux only
//! emits text scripts, so tests use a `HarnessModels` of their own) and Harness open helpers.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use pi_chord::context::{background_context, Context};
use pi_durable::harness::{
    Agent, AgentChange, Change, Conversation, Extension, Harness, HarnessModels, HarnessOptions,
    HarnessSettings, ModelInfo, ModelRef, Models, PartialRetryPolicy, Registry, StreamOptions,
    ToolExecutionResult, ToolRegistration,
};
use pi_durable::storage::MemoryStorage;
use pi_durable::types::{EntryQuery, EntryRecord, ScanOrder, Storage};
use pi_durable::{Error, Result};
use serde_json::{json, Value};

pub fn ctx() -> &'static Context {
    background_context()
}

/// What the faux model does for one request.
pub enum Step {
    /// Return this message.
    Message(Value),
    /// Compute the message from the request's messages.
    With(Box<dyn FnOnce(&[Value]) -> Value + Send>),
    /// Wait for the request's abort signal, then return an aborted message.
    Hang(Arc<tokio::sync::Notify>),
    /// Emit one partial with this text, wait for the abort signal, then return an aborted message.
    PartialThenHang(String, Arc<tokio::sync::Notify>),
    /// Wait for the notification (or the abort signal, then an aborted message), then return the message.
    Gated(Arc<tokio::sync::Notify>, Value),
    /// Emit each partial with `delay_ms` between them, then return the final message.
    Stream(Vec<Value>, u64, Value),
}

/// A scripted model layer. Records every request's messages.
pub struct Faux {
    steps: Mutex<VecDeque<Step>>,
    requests: Mutex<Vec<Vec<Value>>>,
    calls: AtomicUsize,
}

impl Faux {
    pub fn new() -> Arc<Faux> {
        Arc::new(Faux {
            steps: Mutex::new(VecDeque::new()),
            requests: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        })
    }

    pub fn push(&self, step: Step) {
        self.steps.lock().push_back(step);
    }

    pub fn respond(&self, messages: impl IntoIterator<Item = Value>) {
        for message in messages {
            self.push(Step::Message(message));
        }
    }

    pub fn pending(&self) -> usize {
        self.steps.lock().len()
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    pub fn requests(&self) -> Vec<Vec<Value>> {
        self.requests.lock().clone()
    }
}

#[async_trait]
impl HarnessModels for Faux {
    fn get_model(&self, provider: &str, model_id: &str) -> Option<ModelInfo> {
        (provider == "faux" && model_id == "faux").then(|| ModelInfo {
            provider: "faux".into(),
            id: "faux".into(),
            api: "faux".into(),
            context_window: 128_000,
            max_tokens: 4096,
        })
    }

    async fn stream(
        &self,
        _model: &ModelInfo,
        messages: &[Value],
        options: &StreamOptions,
        on_partial: pi_durable::harness::models::PartialSink<'_>,
    ) -> Result<Value> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().push(messages.to_vec());
        let step = self.steps.lock().pop_front();
        match step {
            None => Ok(error_message("faux has no scripted response")),
            Some(Step::Message(message)) => Ok(message),
            Some(Step::With(compute)) => Ok(compute(messages)),
            Some(Step::Hang(reached)) => {
                reached.notify_one();
                if let Some(signal) = &options.signal {
                    signal.wait().await;
                }
                Ok(aborted_message(""))
            }
            Some(Step::Gated(release, message)) => match &options.signal {
                Some(signal) => {
                    tokio::select! {
                        _ = release.notified() => Ok(message),
                        _ = signal.wait() => Ok(aborted_message("")),
                    }
                }
                None => {
                    release.notified().await;
                    Ok(message)
                }
            },
            Some(Step::Stream(partials, delay_ms, last)) => {
                for partial in &partials {
                    on_partial(partial);
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                }
                Ok(last)
            }
            Some(Step::PartialThenHang(text, reached)) => {
                let partial = assistant_with(&text, &[], "stop");
                on_partial(&partial);
                reached.notify_one();
                if let Some(signal) = &options.signal {
                    signal.wait().await;
                }
                Ok(aborted_message(&text))
            }
        }
    }
}

fn usage(input: u64, output: u64) -> Value {
    json!({
        "input": input, "output": output, "cacheRead": 0, "cacheWrite": 0, "totalTokens": input + output,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}
    })
}

pub fn assistant_with(text: &str, calls: &[(&str, &str, Value)], stop: &str) -> Value {
    // A tool-only response carries no text block, like the TS fixtures
    // (`fauxAssistantMessage([fauxToolCall(...)])`).
    let mut content = Vec::new();
    if !text.is_empty() || calls.is_empty() {
        content.push(json!({"type": "text", "text": text}));
    }
    for (id, name, arguments) in calls {
        content.push(json!({"type": "toolCall", "id": id, "name": name, "arguments": arguments}));
    }
    json!({
        "role": "assistant", "content": content, "api": "faux", "provider": "faux", "model": "faux",
        "usage": usage(10, 5), "stopReason": stop, "timestamp": 2
    })
}

pub fn assistant(text: &str) -> Value {
    assistant_with(text, &[], "stop")
}

pub fn assistant_calls(text: &str, calls: &[(&str, &str, Value)]) -> Value {
    assistant_with(text, calls, "toolUse")
}

pub fn error_message(text: &str) -> Value {
    let mut message = assistant_with("", &[], "error");
    message["content"] = json!([]);
    message["errorMessage"] = json!(text);
    message
}

pub fn aborted_message(text: &str) -> Value {
    let mut message = assistant_with(text, &[], "aborted");
    message["errorMessage"] = json!("Request was aborted");
    message
}

pub fn text_of(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Compact message rendering for assertions.
pub fn describe(message: &Value) -> String {
    match message["role"].as_str().unwrap_or("") {
        "user" => format!("user:{}", text_of(message)),
        "assistant" => format!("assistant:{}", text_of(message)),
        "toolResult" => format!(
            "result:{}:{}",
            message["toolCallId"].as_str().unwrap_or(""),
            text_of(message)
        ),
        "system" => format!(
            "system:{}",
            message["sections"]
                .as_object()
                .map(|s| s.keys().cloned().collect::<Vec<_>>().join(","))
                .unwrap_or_default()
        ),
        other => other.to_owned(),
    }
}

/// A tool that returns `text`.
pub fn text_tool(name: &str, text: &'static str) -> ToolRegistration {
    ToolRegistration::new(
        name,
        format!("{name} tool"),
        json!({"type": "object", "properties": {}}),
        move |_, _, _| async move { Ok(ToolExecutionResult::text(text)) },
    )
}

pub struct Setup {
    pub registry: Registry,
    pub faux: Arc<Faux>,
    pub settings: Arc<Mutex<HarnessSettings>>,
    pub reports: Arc<Mutex<Vec<String>>>,
}

pub fn setup() -> Setup {
    let settings = HarnessSettings {
        retry: PartialRetryPolicy {
            enabled: Some(true),
            max_retries: Some(2),
            base_delay_ms: Some(1),
            max_agent_delay_ms: None,
        },
        ..Default::default()
    };
    Setup {
        registry: Registry::new(),
        faux: Faux::new(),
        settings: Arc::new(Mutex::new(settings)),
        reports: Arc::new(Mutex::new(Vec::new())),
    }
}

pub fn memory() -> Arc<MemoryStorage> {
    Arc::new(MemoryStorage::new())
}

pub fn install(registry: &Registry, extension: Extension) {
    registry.install(extension).expect("install extension");
}

/// Open a Harness over `storage`, with the root conversation using the faux model.
pub async fn open_chat(storage: Arc<dyn Storage>, setup: &Setup) -> (Harness, Conversation) {
    let harness = open(storage, setup).await;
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

pub async fn open(storage: Arc<dyn Storage>, setup: &Setup) -> Harness {
    let models: Models = setup.faux.clone();
    let settings = setup.settings.clone();
    let reports = setup.reports.clone();
    let mut options = HarnessOptions::new(models, setup.registry.clone());
    options.settings = Some(Arc::new(move || settings.lock().clone()));
    options.on_report = Some(Arc::new(move |error: &Error| {
        reports.lock().push(error.to_string())
    }));
    Harness::open(storage, options, ctx())
        .await
        .expect("open harness")
}

pub async fn all_entries(conversation: &Conversation) -> Vec<EntryRecord> {
    let query = EntryQuery {
        order: Some(ScanOrder::Ascending),
        ..EntryQuery::new(conversation.id)
    };
    conversation
        .entries(query, 1000, None, ctx())
        .await
        .expect("entries")
        .items
}

/// Poll `check` until it is true; fails the test after five seconds.
pub async fn wait_for<F, Fut>(mut check: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if check().await {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "condition not reached in time"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

pub fn kinds(entries: &[EntryRecord]) -> Vec<String> {
    entries.iter().map(|entry| entry.kind.clone()).collect()
}

pub async fn agent_tools(conversation: &Conversation) -> Vec<String> {
    let agent: Agent = conversation.agent(ctx()).await.expect("agent");
    agent.tools.into_iter().map(|tool| tool.name).collect()
}

/// Poll `check` until it returns a value; fails the test after five seconds.
pub async fn wait_value<T, F, Fut>(mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(value) = check().await {
            return value;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "condition not reached in time"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
