//! Scripted model layer and fixtures of the compaction tests (the `script()` / `open()` helpers of
//! `test/harness-compaction.test.ts`). Agent requests and summarization requests are answered from separate queues,
//! and every answer carries a usage estimate like the pi-ai faux provider's (prompt characters over 4).
#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::Arc;

use async_trait::async_trait;
use futures::future::BoxFuture;
use futures::FutureExt;
use parking_lot::Mutex;
use pi_durable::harness::live::{live_doc, LiveState};
use pi_durable::harness::{
    AgentChange, Change, CompactionHooks, CompactionPlan, Conversation, Extension, Harness,
    HarnessModels, HarnessOptions, HarnessSettings, HookApi, ModelInfo, ModelRef, Models,
    NamesChange, PartialCompactionPolicy, PartialRetryPolicy, Registry, StreamOptions,
    SubmissionDraft,
};
use pi_durable::ids::TaskId;
use pi_durable::storage::MemoryStorage;
use pi_durable::types::{
    EntryRecord, Storage, SubmissionRecord, SubmissionStatus, TaskOutcome, TaskRecord, TaskState,
};
use pi_durable::{Error, Result};
use serde_json::{json, Map, Value};

use crate::harness_more_support::Latch;
use crate::harness_support::*;

/// Text of about `tokens` estimated tokens, starting with `label`.
pub fn text(label: &str, tokens: usize) -> String {
    format!(
        "{label} {}",
        "x".repeat((tokens * 4).saturating_sub(label.len() + 1))
    )
}

/// What the faux model sees of one request.
#[derive(Clone)]
pub struct Request {
    pub messages: Vec<Value>,
    pub options: StreamOptions,
    pub model: String,
}

pub type Step = Box<dyn FnOnce(Request) -> BoxFuture<'static, Result<Value>> + Send>;

/// A step that returns `message`.
pub fn msg(message: Value) -> Step {
    Box::new(move |_| async move { Ok(message) }.boxed())
}

/// A step computed by an async closure.
pub fn step<F, Fut>(run: F) -> Step
where
    F: FnOnce(Request) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Value> + Send + 'static,
{
    Box::new(move |request| async move { Ok(run(request).await) }.boxed())
}

/// A step that waits for `gate`, or returns an aborted message when the request is cancelled.
pub fn gated(gate: &Latch, message: Value, reached: Option<&Latch>) -> Step {
    let gate = gate.clone();
    let reached = reached.cloned();
    Box::new(move |request| {
        async move {
            if let Some(reached) = &reached {
                reached.set();
            }
            let abort = async {
                match &request.options.signal {
                    Some(signal) => signal.wait().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = gate.wait() => Ok(message),
                _ = abort => Ok(aborted_message("")),
            }
        }
        .boxed()
    })
}

pub fn failure(error: &str) -> Value {
    error_message(error)
}

pub fn answer(text: &str) -> Value {
    assistant(text)
}

pub const OVERFLOW: &str = "prompt is too long: 250000 tokens > 200000 maximum";

pub struct ModelSpec {
    pub id: &'static str,
    pub context_window: u64,
    pub max_tokens: u64,
}

/// The scripted model layer.
pub struct Script {
    models: Vec<ModelSpec>,
    agent: Mutex<VecDeque<Step>>,
    summaries: Mutex<VecDeque<Step>>,
    agent_requests: Mutex<Vec<Request>>,
    summary_requests: Mutex<Vec<Request>>,
    fail_stream: Mutex<Option<String>>,
    present: Mutex<bool>,
}

fn is_summary_request(messages: &[Value]) -> bool {
    messages.first().is_some_and(|first| {
        first["role"] == "system"
            && first["content"].as_str().is_some_and(|content| {
                content.starts_with("You are a context summarization assistant")
            })
    })
}

fn message_text(message: &Value) -> String {
    match message["role"].as_str().unwrap_or("") {
        "system" => {
            let mut parts = vec![message["content"].as_str().unwrap_or("").to_owned()];
            if let Some(sections) = message["sections"].as_object() {
                parts.extend(
                    sections
                        .values()
                        .filter_map(|value| value.as_str().map(str::to_owned)),
                );
            }
            parts.join("\n")
        }
        _ => text_of(message),
    }
}

impl Script {
    pub fn new(models: Vec<ModelSpec>) -> Arc<Script> {
        Arc::new(Script {
            models,
            agent: Mutex::new(VecDeque::new()),
            summaries: Mutex::new(VecDeque::new()),
            agent_requests: Mutex::new(Vec::new()),
            summary_requests: Mutex::new(Vec::new()),
            fail_stream: Mutex::new(None),
            present: Mutex::new(true),
        })
    }

    pub fn agent(&self, step: Step) {
        self.agent.lock().push_back(step);
    }

    pub fn agent_msg(&self, message: Value) {
        self.agent(msg(message));
    }

    pub fn summary(&self, step: Step) {
        self.summaries.lock().push_back(step);
    }

    pub fn summary_msg(&self, message: Value) {
        self.summary(msg(message));
    }

    pub fn agent_requests(&self) -> Vec<Request> {
        self.agent_requests.lock().clone()
    }

    pub fn summary_requests(&self) -> Vec<Request> {
        self.summary_requests.lock().clone()
    }

    /// Make the next summarization request fail with a provider-layer error (a throw in TypeScript).
    pub fn fail_next_summary_stream(&self, error: &str) {
        *self.fail_stream.lock() = Some(error.to_owned());
    }

    /// Hide every model, as a reopened process without the provider.
    pub fn hide_models(&self) {
        *self.present.lock() = false;
    }
}

#[async_trait]
impl HarnessModels for Script {
    fn get_model(&self, provider: &str, model_id: &str) -> Option<ModelInfo> {
        if !*self.present.lock() || provider != "faux" {
            return None;
        }
        self.models
            .iter()
            .find(|model| model.id == model_id)
            .map(|model| ModelInfo {
                provider: "faux".into(),
                id: model.id.into(),
                api: "faux".into(),
                context_window: model.context_window,
                max_tokens: model.max_tokens,
            })
    }

    async fn stream(
        &self,
        model: &ModelInfo,
        messages: &[Value],
        options: &StreamOptions,
        _on_partial: pi_durable::harness::models::PartialSink<'_>,
    ) -> Result<Value> {
        let summary = is_summary_request(messages);
        let request = Request {
            messages: messages.to_vec(),
            options: options.clone(),
            model: model.id.clone(),
        };
        let (requests, queue) = if summary {
            (&self.summary_requests, &self.summaries)
        } else {
            (&self.agent_requests, &self.agent)
        };
        requests.lock().push(request.clone());
        if summary {
            if let Some(error) = self.fail_stream.lock().take() {
                return Err(Error::msg(error));
            }
        }
        let step = queue.lock().pop_front();
        let Some(step) = step else {
            return Err(Error::msg(format!(
                "No scripted {} response",
                if summary { "summary" } else { "agent" }
            )));
        };
        let mut message = step(request).await?;
        // The faux provider's usage estimate: prompt characters over 4, output characters over 4.
        let prompt = messages
            .iter()
            .map(|m| format!("{}:{}", m["role"].as_str().unwrap_or(""), message_text(m)))
            .collect::<Vec<_>>()
            .join("\n\n");
        let input = (prompt.chars().count() as u64).div_ceil(4);
        let output = (text_of(&message).chars().count() as u64).div_ceil(4);
        message["usage"] = json!({
            "input": input, "output": output, "cacheRead": 0, "cacheWrite": 0, "totalTokens": input + output,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}
        });
        message["model"] = json!(model.id);
        Ok(message)
    }
}

/// Small thresholds: no automatic compaction unless a test enables it.
pub fn manual() -> PartialCompactionPolicy {
    PartialCompactionPolicy {
        enabled: Some(false),
        reserve_tokens: Some(1000),
        keep_recent_tokens: Some(150),
        background_tokens: Some(0),
    }
}

pub fn policy(enabled: bool, reserve: u64, keep: u64, background: u64) -> PartialCompactionPolicy {
    PartialCompactionPolicy {
        enabled: Some(enabled),
        reserve_tokens: Some(reserve),
        keep_recent_tokens: Some(keep),
        background_tokens: Some(background),
    }
}

pub struct Chat {
    pub harness: Harness,
    pub root: Conversation,
    pub registry: Registry,
    pub settings: Arc<Mutex<HarnessSettings>>,
    pub reports: Arc<Mutex<Vec<String>>>,
    pub faux: Arc<Script>,
    pub now: Arc<Mutex<Option<u64>>>,
}

pub struct OpenOptions {
    pub policy: PartialCompactionPolicy,
    pub models: Vec<ModelSpec>,
    pub storage: Arc<dyn Storage>,
    pub fixed_clock: Option<u64>,
}

impl OpenOptions {
    pub fn new() -> OpenOptions {
        OpenOptions::with_window(100_000)
    }

    pub fn with_window(window: u64) -> OpenOptions {
        OpenOptions {
            policy: manual(),
            models: vec![ModelSpec {
                id: "faux-1",
                context_window: window,
                max_tokens: 900,
            }],
            storage: memory(),
            fixed_clock: None,
        }
    }
}

pub async fn fresh() -> Chat {
    fresh_with(OpenOptions::new()).await
}

pub async fn fresh_window(window: u64) -> Chat {
    fresh_with(OpenOptions::with_window(window)).await
}

pub fn preamble(registry: &Registry) {
    let mut part = pi_durable::harness::section("preamble", |_, _| async {
        Ok(Some("You are helpful.".to_owned()))
    });
    part.tag = Some(false);
    install(registry, Extension::new("preamble").with_section(part));
}

pub async fn fresh_with(options: OpenOptions) -> Chat {
    let registry = Registry::new();
    let faux = Script::new(options.models);
    preamble(&registry);
    let chat = start(
        registry,
        faux,
        options.storage,
        options.policy,
        options.fixed_clock,
        None,
    )
    .await;
    chat
}

/// Open a Harness (and its root) over `storage` with the given registry and script.
pub async fn start(
    registry: Registry,
    faux: Arc<Script>,
    storage: Arc<dyn Storage>,
    policy: PartialCompactionPolicy,
    fixed_clock: Option<u64>,
    clock: Option<Arc<Mutex<Option<u64>>>>,
) -> Chat {
    let settings = Arc::new(Mutex::new(HarnessSettings {
        stream: Some(
            json!({"cacheRetention": "none"})
                .as_object()
                .unwrap()
                .clone(),
        ),
        compaction: policy,
        retry: PartialRetryPolicy {
            enabled: Some(true),
            max_retries: Some(2),
            base_delay_ms: Some(1),
            max_agent_delay_ms: None,
        },
        ..Default::default()
    }));
    let reports = Arc::new(Mutex::new(Vec::new()));
    let now = clock.unwrap_or_else(|| Arc::new(Mutex::new(fixed_clock)));
    let models: Models = faux.clone();
    let mut harness_options = HarnessOptions::new(models, registry.clone());
    {
        let settings = settings.clone();
        harness_options.settings = Some(Arc::new(move || settings.lock().clone()));
    }
    {
        let reports = reports.clone();
        harness_options.on_report = Some(Arc::new(move |error: &Error| {
            reports.lock().push(error.to_string())
        }));
    }
    {
        let now = now.clone();
        harness_options.now = Some(Arc::new(move || {
            (*now.lock()).unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0)
            })
        }));
    }
    let harness = Harness::open(storage, harness_options, ctx())
        .await
        .expect("open harness");
    let root = harness
        .root(
            Some(AgentChange {
                model: Change::Set(ModelRef::new("faux", "faux-1")),
                ..Default::default()
            }),
            ctx(),
        )
        .await
        .expect("root");
    harness.resume().unwrap();
    Chat {
        harness,
        root,
        registry,
        settings,
        reports,
        faux,
        now,
    }
}

impl Chat {
    pub fn compaction(&self, policy: PartialCompactionPolicy) {
        self.settings.lock().compaction = policy;
    }

    pub fn set_stream(&self, stream: Value) {
        self.settings.lock().stream = Some(stream.as_object().unwrap().clone());
    }

    pub fn set_retry(&self, max_retries: u32, base_delay_ms: u64) {
        self.settings.lock().retry = PartialRetryPolicy {
            enabled: Some(true),
            max_retries: Some(max_retries),
            base_delay_ms: Some(base_delay_ms),
            max_agent_delay_ms: None,
        };
    }

    /// Reopen the same storage with the same registry, script and settings (a process restart).
    pub async fn reopen(self, storage: Arc<dyn Storage>) -> Chat {
        let policy = self.settings.lock().compaction.clone();
        let chat = start(
            self.registry.clone(),
            self.faux.clone(),
            storage,
            policy,
            None,
            Some(self.now.clone()),
        )
        .await;
        *chat.settings.lock() = self.settings.lock().clone();
        chat
    }

    /// Run one turn: `user` answered by `reply`.
    pub async fn turn(&self, user: &str, reply: &str) {
        self.faux.agent_msg(answer(reply));
        let submission = self
            .root
            .submit(SubmissionDraft::input(user), ctx())
            .await
            .unwrap();
        assert_eq!(
            submission.wait(ctx()).await.unwrap().status,
            SubmissionStatus::Done
        );
    }

    /// Three turns of about 100-token messages.
    pub async fn history(&self) {
        self.turn(&text("u1", 100), &text("a1", 100)).await;
        self.turn(&text("u2", 100), &text("a2", 100)).await;
        self.turn(&text("u3", 100), &text("a3", 100)).await;
    }

    pub async fn outcome(&self, id: TaskId) -> TaskOutcome {
        match self.harness.wait_for_task(id, ctx()).await.unwrap().state {
            TaskState::Terminal { outcome } => outcome,
            other => panic!("not terminal: {other:?}"),
        }
    }

    /// The submission a completed compaction placed or queued.
    pub async fn placed(&self, id: TaskId) -> pi_durable::harness::Submission {
        let submission_id = match self.outcome(id).await {
            TaskOutcome::Completed { result } => {
                serde_json::from_value(result["submissionId"].clone())
                    .expect("a submission id in the result")
            }
            other => panic!("compaction did not complete: {other:?}"),
        };
        self.harness
            .submission(submission_id, ctx())
            .await
            .unwrap()
            .expect("submission")
    }

    pub async fn result_json(&self, id: TaskId) -> Value {
        match self.outcome(id).await {
            TaskOutcome::Completed { result } => result,
            other => panic!("compaction did not complete: {other:?}"),
        }
    }

    pub async fn kinds(&self) -> Vec<String> {
        kinds(&all_entries(&self.root).await)
    }

    pub async fn live(&self) -> LiveState {
        self.harness
            .session()
            .snapshot_as::<LiveState>(live_doc(), self.root.id, ctx())
            .await
            .expect("live")
            .unwrap_or_default()
    }

    pub async fn messages(&self) -> Vec<Value> {
        self.root.context(ctx(), None).await.unwrap().messages
    }

    pub async fn compact(&self) -> TaskId {
        self.root.compact(None, ctx()).await.unwrap()
    }

    /// Compaction tasks that are live in the harness.
    pub async fn compaction_tasks(&self) -> Vec<TaskRecord> {
        let inspection = self.harness.inspect(ctx()).await.unwrap();
        inspection
            .tasks
            .into_iter()
            .map(|task| task.record)
            .filter(|record| record.kind == "pi.compaction")
            .collect()
    }

    /// Ledger of the faux model.
    pub async fn usage(&self) -> Value {
        let state = self
            .harness
            .session()
            .snapshot_as::<pi_durable::harness::usage::UsageState>(
                pi_durable::harness::usage::usage_doc(),
                self.root.id,
                ctx(),
            )
            .await
            .unwrap()
            .expect("usage");
        serde_json::to_value(&state).unwrap()["models"]["faux/faux-1"].clone()
    }

    pub async fn usage_input(&self) -> u64 {
        self.usage().await["input"].as_u64().unwrap()
    }
}

pub fn user_text(message: &Value) -> String {
    text_of(message)
}

/// Text of the first user message; a leading baseline system message comes before it.
pub fn first_user_text(messages: &[Value]) -> String {
    messages
        .iter()
        .find(|message| message["role"] == "user")
        .map(user_text)
        .unwrap_or_default()
}

pub fn roles(messages: &[Value]) -> Vec<String> {
    messages
        .iter()
        .map(|message| message["role"].as_str().unwrap_or("").to_owned())
        .collect()
}

pub fn status_of(record: &SubmissionRecord) -> SubmissionStatus {
    record.status
}

/// A hook of `pi.compaction` made of one closure.
pub struct FnCompactionHook {
    decide: Box<
        dyn Fn(
                &CompactionPlan,
                &HookApi,
                &pi_chord::context::Context,
            )
                -> BoxFuture<'static, Result<Option<pi_durable::harness::CompactionDecision>>>
            + Send
            + Sync,
    >,
}

pub fn compaction_hook<F, Fut>(decide: F) -> FnCompactionHook
where
    F: Fn(CompactionPlan, HookApi) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<Option<pi_durable::harness::CompactionDecision>>>
        + Send
        + 'static,
{
    FnCompactionHook {
        decide: Box::new(move |plan, api, _| decide(plan.clone(), api.clone()).boxed()),
    }
}

pub fn compaction_hook_with_context<F, Fut>(decide: F) -> FnCompactionHook
where
    F: Fn(CompactionPlan, HookApi, pi_chord::context::Context) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<Option<pi_durable::harness::CompactionDecision>>>
        + Send
        + 'static,
{
    FnCompactionHook {
        decide: Box::new(move |plan, api, context| {
            decide(plan.clone(), api.clone(), context.clone()).boxed()
        }),
    }
}

#[async_trait]
impl CompactionHooks for FnCompactionHook {
    async fn before_compact(
        &self,
        plan: &CompactionPlan,
        api: &HookApi,
        context: &pi_chord::context::Context,
    ) -> Result<Option<pi_durable::harness::CompactionDecision>> {
        (self.decide)(plan, api, context).await
    }
}

static HOOKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn add_compaction_hook(registry: &Registry, hook: FnCompactionHook) {
    let name = format!(
        "compaction-hooks:{}",
        HOOKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    );
    install(
        registry,
        Extension::new(name).with_hook(pi_durable::harness::compaction_hook(hook)),
    );
}

pub fn decline_hook(registry: &Registry) {
    add_compaction_hook(
        registry,
        compaction_hook(|_, _| async {
            Ok(Some(pi_durable::harness::CompactionDecision::Decline))
        }),
    );
}

pub fn tools_named(names: &[&str]) -> AgentChange {
    AgentChange {
        tools: Change::Set(NamesChange::List(
            names.iter().map(|name| (*name).to_owned()).collect(),
        )),
        ..Default::default()
    }
}

pub fn entry_user_text(record: &EntryRecord) -> String {
    record
        .model
        .as_ref()
        .and_then(|model| model.first())
        .map(user_text)
        .unwrap_or_default()
}

pub fn empty_object() -> Map<String, Value> {
    Map::new()
}

pub async fn sleep_ms(ms: u64) {
    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
}

pub fn memory_storage() -> Arc<MemoryStorage> {
    Arc::new(MemoryStorage::new())
}

/// Collected agent events of one conversation, as batches (one per commit).
pub struct Events {
    pub batches: Arc<Mutex<Vec<Vec<Value>>>>,
    pub stream: pi_durable::harness::AgentEventStream,
}

impl Events {
    pub async fn watch(conversation: &Conversation) -> Events {
        let stream = conversation
            .watch_events(ctx())
            .await
            .expect("watch events");
        let batches: Arc<Mutex<Vec<Vec<Value>>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = batches.clone();
        stream
            .start(move |events, _| {
                sink.lock().push(events);
                async { Ok(()) }.boxed()
            })
            .expect("start");
        Events { batches, stream }
    }

    pub fn all(&self) -> Vec<Value> {
        self.batches.lock().iter().flatten().cloned().collect()
    }

    pub fn has(&self, kind: &str) -> bool {
        self.all().iter().any(|event| event["type"] == kind)
    }

    pub fn types(&self) -> Vec<String> {
        self.all()
            .iter()
            .map(|event| event["type"].as_str().unwrap_or("").to_owned())
            .collect()
    }

    pub async fn wait_for(&self, kind: &'static str) {
        let batches = self.batches.clone();
        wait_for(|| {
            let found = batches
                .lock()
                .iter()
                .flatten()
                .any(|event| event["type"] == kind);
            async move { found }
        })
        .await;
    }
}

/// Add a one-section extension named `section:<key>`; `render` runs at every rendering.
pub fn add_section<F, Fut>(registry: &Registry, key: &str, tag: bool, render: F)
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = String> + Send + 'static,
{
    let mut part = pi_durable::harness::section(key.to_owned(), move |_, _| {
        let text = render();
        async move { Ok(Some(text.await)) }
    });
    if !tag {
        part.tag = Some(false);
    }
    install(
        registry,
        Extension::new(format!("section:{key}")).with_section(part),
    );
}

impl Chat {
    pub async fn usage_state(&self) -> Value {
        let state = self
            .harness
            .session()
            .snapshot_as::<pi_durable::harness::usage::UsageState>(
                pi_durable::harness::usage::usage_doc(),
                self.root.id,
                ctx(),
            )
            .await
            .unwrap()
            .expect("usage");
        serde_json::to_value(&state).unwrap()
    }
}
