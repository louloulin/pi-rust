//! Helpers shared by `harness_tools_more`, `harness_tools_recovery`, `harness_nested_tools`,
//! `harness_nested_tools_restart`, `harness_structured`, `harness_generation_more` and `harness_generation_recovery`
//! (the closure-based counterparts of the TypeScript `defineTool`/`addHooks` helpers). Each of those files declares
//! `mod harness_support; mod harness_more_support;`.
#![allow(dead_code)]

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::future::BoxFuture;
use futures::FutureExt;
use pi_chord::context::Context;
use pi_durable::harness::live::{live_doc, LiveState};
use pi_durable::harness::{
    generation_hook, tool_hook, BeforeToolDecision, Conversation, Extension, GenerationHooks,
    Harness, HookApi, Registry, SubmissionDraft, ToolExecutionApi, ToolExecutionResult,
    ToolHookCall, ToolHooks, ToolRegistration, UserInput,
};
use pi_durable::ids::EntryId;
use pi_durable::types::{EntryRecord, TaskQuery, TaskRecord, TaskState};
use pi_durable::{Error, Result};
use serde_json::{json, Value};

use crate::harness_support::*;

/// A latch that stays set once set; any number of waiters.
#[derive(Clone)]
pub struct Latch(Arc<tokio::sync::watch::Sender<bool>>);

impl Latch {
    pub fn new() -> Latch {
        Latch(Arc::new(tokio::sync::watch::channel(false).0))
    }

    pub fn set(&self) {
        self.0.send_replace(true);
    }

    pub fn is_set(&self) -> bool {
        *self.0.borrow()
    }

    pub async fn wait(&self) {
        let mut receiver = self.0.subscribe();
        let _ = receiver.wait_for(|set| *set).await;
    }
}

/// Wait until `context` is aborted, then fail; for handlers that block until cancelled.
pub async fn aborted<T>(context: &Context) -> Result<T> {
    if let Some(signal) = context.abort_signal() {
        signal.wait().await;
    }
    Err(Error::msg("aborted"))
}

/// Whether `handle` finished within a short grace period.
pub async fn settled<T>(handle: &tokio::task::JoinHandle<T>) -> bool {
    tokio::time::sleep(Duration::from_millis(60)).await;
    handle.is_finished()
}

pub fn params() -> Value {
    json!({"type": "object", "properties": {"text": {"type": "string"}}})
}

/// A tool named `name` with the `{ text? }` parameters and `execute` as its implementation.
pub fn tool<F, Fut>(name: &str, execute: F) -> ToolRegistration
where
    F: Fn(serde_json::Map<String, Value>, ToolExecutionApi, Context) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<ToolExecutionResult>> + Send + 'static,
{
    ToolRegistration::new(name, format!("The {name} tool"), params(), execute)
}

/// A tool with an empty result.
pub fn noop_tool(name: &str) -> ToolRegistration {
    tool(name, |_, _, _| async {
        Ok(ToolExecutionResult {
            output: Some(vec![]),
            ..Default::default()
        })
    })
}

/// Install a one-tool extension named `tool:<name>`; installing again replaces it in place.
pub fn add_tool(registry: &Registry, tool: ToolRegistration) {
    let name = format!("tool:{}", tool.name);
    install(registry, Extension::new(name).with_tool(tool));
}

pub fn remove_tool(registry: &Registry, name: &str) {
    registry
        .uninstall(&format!("tool:{name}"))
        .expect("uninstall");
}

static HOOK_EXTENSIONS: AtomicUsize = AtomicUsize::new(0);

fn hook_name() -> String {
    format!(
        "hooks:{}",
        HOOK_EXTENSIONS.fetch_add(1, Ordering::SeqCst) + 1
    )
}

type BeforeFn = Arc<
    dyn Fn(ToolHookCall, HookApi, Context) -> BoxFuture<'static, Result<Option<BeforeToolDecision>>>
        + Send
        + Sync,
>;
type AfterFn = Arc<
    dyn Fn(
            ToolHookCall,
            ToolExecutionResult,
            HookApi,
            Context,
        ) -> BoxFuture<'static, Result<Option<ToolExecutionResult>>>
        + Send
        + Sync,
>;

/// Tool hooks built from closures.
#[derive(Default)]
pub struct FnToolHooks {
    before: Option<BeforeFn>,
    after: Option<AfterFn>,
}

impl FnToolHooks {
    pub fn new() -> FnToolHooks {
        FnToolHooks::default()
    }

    pub fn before<F, Fut>(mut self, hook: F) -> Self
    where
        F: Fn(ToolHookCall, HookApi, Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<BeforeToolDecision>>> + Send + 'static,
    {
        self.before = Some(Arc::new(move |call, api, context| {
            hook(call, api, context).boxed()
        }));
        self
    }

    pub fn after<F, Fut>(mut self, hook: F) -> Self
    where
        F: Fn(ToolHookCall, ToolExecutionResult, HookApi, Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<ToolExecutionResult>>> + Send + 'static,
    {
        self.after = Some(Arc::new(move |call, result, api, context| {
            hook(call, result, api, context).boxed()
        }));
        self
    }
}

#[async_trait]
impl ToolHooks for FnToolHooks {
    async fn before_tool(
        &self,
        call: &ToolHookCall,
        api: &HookApi,
        context: &Context,
    ) -> Result<Option<BeforeToolDecision>> {
        match &self.before {
            Some(hook) => hook(call.clone(), api.clone(), context.clone()).await,
            None => Ok(None),
        }
    }

    async fn after_tool(
        &self,
        call: &ToolHookCall,
        result: &ToolExecutionResult,
        api: &HookApi,
        context: &Context,
    ) -> Result<Option<ToolExecutionResult>> {
        match &self.after {
            Some(hook) => hook(call.clone(), result.clone(), api.clone(), context.clone()).await,
            None => Ok(None),
        }
    }
}

/// Install an extension with one tool-hook registration.
pub fn add_tool_hooks(registry: &Registry, hooks: FnToolHooks) {
    install(
        registry,
        Extension::new(hook_name()).with_hook(tool_hook(hooks)),
    );
}

pub fn block(reason: &str) -> Result<Option<BeforeToolDecision>> {
    Ok(Some(BeforeToolDecision {
        block: Some(reason.to_owned()),
        ..Default::default()
    }))
}

type BeforeRequestFn = Arc<
    dyn Fn(Vec<Value>, HookApi, Context) -> BoxFuture<'static, Result<Option<Vec<Value>>>>
        + Send
        + Sync,
>;
type AfterResponseFn =
    Arc<dyn Fn(Value, HookApi, Context) -> BoxFuture<'static, Result<()>> + Send + Sync>;
type OnYieldFn = Arc<
    dyn Fn(Value, HookApi, Context) -> BoxFuture<'static, Result<Option<UserInput>>> + Send + Sync,
>;
type AfterToolsFn = Arc<
    dyn Fn(EntryId, Vec<EntryId>, HookApi, Context) -> BoxFuture<'static, Result<()>> + Send + Sync,
>;

/// Generation hooks built from closures.
#[derive(Default)]
pub struct FnGenHooks {
    before_request: Option<BeforeRequestFn>,
    after_response: Option<AfterResponseFn>,
    on_yield: Option<OnYieldFn>,
    after_tools: Option<AfterToolsFn>,
}

impl FnGenHooks {
    pub fn new() -> FnGenHooks {
        FnGenHooks::default()
    }

    pub fn before_request<F, Fut>(mut self, hook: F) -> Self
    where
        F: Fn(Vec<Value>, HookApi, Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<Vec<Value>>>> + Send + 'static,
    {
        self.before_request = Some(Arc::new(move |m, a, c| hook(m, a, c).boxed()));
        self
    }

    pub fn after_response<F, Fut>(mut self, hook: F) -> Self
    where
        F: Fn(Value, HookApi, Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.after_response = Some(Arc::new(move |m, a, c| hook(m, a, c).boxed()));
        self
    }

    pub fn on_yield<F, Fut>(mut self, hook: F) -> Self
    where
        F: Fn(Value, HookApi, Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<UserInput>>> + Send + 'static,
    {
        self.on_yield = Some(Arc::new(move |m, a, c| hook(m, a, c).boxed()));
        self
    }

    pub fn after_tools<F, Fut>(mut self, hook: F) -> Self
    where
        F: Fn(EntryId, Vec<EntryId>, HookApi, Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.after_tools = Some(Arc::new(move |e, r, a, c| hook(e, r, a, c).boxed()));
        self
    }
}

#[async_trait]
impl GenerationHooks for FnGenHooks {
    async fn before_request(
        &self,
        messages: &[Value],
        api: &HookApi,
        context: &Context,
    ) -> Result<Option<Vec<Value>>> {
        match &self.before_request {
            Some(hook) => hook(messages.to_vec(), api.clone(), context.clone()).await,
            None => Ok(None),
        }
    }

    async fn after_response(
        &self,
        message: &Value,
        api: &HookApi,
        context: &Context,
    ) -> Result<()> {
        match &self.after_response {
            Some(hook) => hook(message.clone(), api.clone(), context.clone()).await,
            None => Ok(()),
        }
    }

    async fn on_yield(
        &self,
        answer: &Value,
        api: &HookApi,
        context: &Context,
    ) -> Result<Option<UserInput>> {
        match &self.on_yield {
            Some(hook) => hook(answer.clone(), api.clone(), context.clone()).await,
            None => Ok(None),
        }
    }

    async fn after_tools(
        &self,
        assistant: EntryId,
        results: &[EntryId],
        api: &HookApi,
        context: &Context,
    ) -> Result<()> {
        match &self.after_tools {
            Some(hook) => hook(assistant, results.to_vec(), api.clone(), context.clone()).await,
            None => Ok(()),
        }
    }
}

/// Install an extension with one generation-hook registration.
pub fn add_gen_hooks(registry: &Registry, hooks: FnGenHooks) {
    install(
        registry,
        Extension::new(hook_name()).with_hook(generation_hook(hooks)),
    );
}

/// A tool-calling answer with one call per `(name, arguments, id)`.
pub fn calls(list: &[(&str, Value, &str)]) -> Value {
    let converted: Vec<(&str, &str, Value)> = list
        .iter()
        .map(|(name, args, id)| (*id, *name, args.clone()))
        .collect();
    assistant_calls("", &converted)
}

pub fn call(name: &str, id: &str) -> Value {
    calls(&[(name, json!({}), id)])
}

pub fn done() -> Value {
    assistant("done")
}

/// The tool result messages of `entries`, in entry order.
pub fn results(entries: &[EntryRecord]) -> Vec<Value> {
    entries
        .iter()
        .filter(|entry| entry.kind == "pi.tool-result")
        .map(|entry| entry.model.as_ref().expect("tool result model")[0].clone())
        .collect()
}

/// Content of a tool result message: text items as they are, other items as `[type]`, joined with `|`.
pub fn result_text(message: &Value) -> String {
    message["content"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| match item["type"].as_str() {
                    Some("text") => item["text"].as_str().unwrap_or("").to_owned(),
                    other => format!("[{}]", other.unwrap_or("")),
                })
                .collect::<Vec<_>>()
                .join("|")
        })
        .unwrap_or_default()
}

pub fn result_for<'a>(all: &'a [Value], call_id: &str) -> &'a Value {
    all.iter()
        .find(|message| message["toolCallId"] == call_id)
        .unwrap_or_else(|| panic!("no result for {call_id}"))
}

/// What `run` returns.
pub struct Run {
    pub harness: Harness,
    pub root: Conversation,
    pub entries: Vec<EntryRecord>,
    pub status: pi_durable::types::SubmissionStatus,
}

/// Open a fresh conversation, submit "go" and wait for it to settle.
pub async fn run(setup: &Setup, responses: impl IntoIterator<Item = Value>) -> Run {
    setup.faux.respond(responses);
    let (harness, root) = open_chat(memory(), setup).await;
    harness.resume().unwrap();
    let settled = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    let entries = all_entries(&root).await;
    Run {
        harness,
        root,
        entries,
        status: settled.status,
    }
}

pub async fn live(harness: &Harness, conversation: &Conversation) -> LiveState {
    harness
        .session()
        .snapshot_as::<LiveState>(live_doc(), conversation.id, ctx())
        .await
        .expect("live")
        .unwrap_or_default()
}

/// Every task of `kind`, in ID order.
pub async fn tasks_of_kind(harness: &Harness, kind: &str) -> Vec<TaskRecord> {
    let kind = kind.to_owned();
    harness
        .commit(
            move |tx| async move {
                tx.scan_tasks(
                    &TaskQuery {
                        kind: Some(kind),
                        ..Default::default()
                    },
                    200,
                    None,
                )
                .await
                .map(|page| page.items)
            },
            ctx(),
        )
        .await
        .expect("scan tasks")
}

pub async fn tool_tasks(harness: &Harness) -> Vec<TaskRecord> {
    tasks_of_kind(harness, "pi.tool").await
}

/// Nested tool tasks, in ID order.
pub async fn nested_tasks(harness: &Harness) -> Vec<TaskRecord> {
    tool_tasks(harness)
        .await
        .into_iter()
        .filter(|task| task.input["kind"] == "nested")
        .collect()
}

pub async fn tasks_in(harness: &Harness, conversation: &Conversation) -> Vec<TaskRecord> {
    let id = conversation.id;
    harness
        .commit(
            move |tx| async move {
                tx.scan_tasks(
                    &TaskQuery {
                        conversation_id: Some(id),
                        ..Default::default()
                    },
                    200,
                    None,
                )
                .await
                .map(|page| page.items)
            },
            ctx(),
        )
        .await
        .expect("scan tasks")
}

pub fn outcome_of(task: &TaskRecord) -> Option<&pi_durable::types::TaskOutcome> {
    match &task.state {
        TaskState::Terminal { outcome } | TaskState::Completing { outcome } => Some(outcome),
        _ => None,
    }
}

/// Task checkpoint (non-terminal states only).
pub fn checkpoint(task: &TaskRecord) -> Option<Value> {
    match &task.state {
        TaskState::Pending { checkpoint }
        | TaskState::Running { checkpoint }
        | TaskState::Waiting { checkpoint, .. } => Some(checkpoint.clone()),
        _ => None,
    }
}

/// The task id of the tool slot `index` of the live round, once present.
pub async fn tool_task_id(
    harness: &Harness,
    conversation: &Conversation,
) -> pi_durable::ids::TaskId {
    wait_value(|| async {
        live(harness, conversation)
            .await
            .tools
            .and_then(|tools| tools.first().and_then(|slot| slot.task_id))
    })
    .await
}

/// Round-trip a model-issued call's `ToolExecutionApi` output text.
pub fn out(api: &ToolExecutionApi, text: &str) {
    api.output(pi_durable::harness::output::Chunk::Text(text), None)
        .expect("output");
}

/// Submit "go" on `conversation` and wait.
pub async fn go(conversation: &Conversation) -> pi_durable::types::SubmissionRecord {
    conversation
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .wait(ctx())
        .await
        .unwrap()
}
