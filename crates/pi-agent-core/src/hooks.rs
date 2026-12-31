//! Hook trait surfaces — `BeforeToolCall` / `AfterToolCall` / `BeforeTurn` /
//! `AfterTurn` — that match the extension-event hook points in
//! `packages/agent/src/types.ts` and the extension hook points in
//! `packages/coding-agent/src/extensions/types.ts`.
//!
//! `ShouldStopAfterTurnContext` / `PrepareNextTurnContext` /
//! `AgentLoopTurnUpdate` / `AgentHookAdapter` and the matching
//! `ShouldStopHookFn` / `PrepareHookFn` aliases mirror the same hook points
//! in `packages/agent/src/agent-loop.ts`. The aliases use an owned
//! `BoxFuture<'static, _>` (no HRTB) so user callbacks can stash borrowed
//! state by cloning into the owned context before calling the closure —
//! matching the `for<'a>`-broken prototype the original `AgentHookAdapter`
//! silently swallowed.

use std::sync::Arc;

use async_trait::async_trait;
use futures::future::BoxFuture;
use pi_protocol::{
    AgentActivityOutcome, AssistantMessage, Content, Context as AgentContext, ImageContent,
    Message, Model, ToolCall, ToolResult,
};

/// What `before_agent_start` sees (upstream `BeforeAgentStartUserEvent`
/// plus the tool names the prompt options expose).
#[derive(Debug, Clone, Default)]
pub struct BeforeAgentStartInput {
    /// Raw prompt text.
    pub prompt: String,
    /// Images attached to the prompt.
    pub images: Vec<ImageContent>,
    /// The base system prompt for this run.
    pub system_prompt: String,
    /// Names of the tools the run advertises (`systemPromptOptions.selectedTools`).
    pub tool_names: Vec<String>,
}

/// What the `before_agent_start` handlers answered (upstream
/// `BeforeAgentStartCombinedResult`).
#[derive(Debug, Clone, Default)]
pub struct BeforeAgentStartOutput {
    /// Replacement system prompt for this run.
    pub system_prompt: Option<String>,
    /// Custom messages to inject right after the prompt, in handler order.
    pub messages: Vec<Message>,
}

/// What `turn_end` sees (upstream `TurnEndEvent`).
#[derive(Debug, Clone)]
pub struct TurnEndInfo {
    /// Zero-based turn index inside the run.
    pub turn_index: usize,
    /// The assistant message the turn finished with.
    pub message: AssistantMessage,
    /// Tool result messages of the turn.
    pub tool_results: Vec<Message>,
    /// Messages the next request would carry.
    pub context_messages: Vec<Message>,
}

/// A boundary handler's answer (upstream `BoundaryResult`).
#[derive(Debug, Clone, Default)]
pub struct BoundaryResult {
    /// Entry drafts the handlers appended. The port has no session-entry
    /// seam in the loop, so the host applies (or ignores) them.
    pub entries: Vec<serde_json::Value>,
    /// Ensure one more provider request.
    pub continue_run: bool,
}
/// Async lifecycle hooks for the extension events that fire *inside* a run
/// and can rewrite what happens next.
///
/// The loop's [`EventObserver`](crate::agent_loop::EventObserver) is a plain
/// synchronous `Fn`: it fans an event out to every subscriber but cannot
/// await a plugin's answer. The upstream extension events below are
/// request/response — `context` replaces the message list,
/// `before_agent_start` replaces the system prompt — so they need an async
/// seam instead. This trait *is* that seam.
///
/// `pi-agent-core` deliberately does not construct
/// [`ExtensionEvent`](pi_protocol::ExtensionEvent) values here: the JS
/// runtime lives in `pi-coding-agent`, which implements this trait and owns
/// the construction + dispatch (`crate::extensions::lifecycle`). Every
/// default implementation is a no-op, so a host that implements only one
/// method does not affect the others.
#[async_trait]
pub trait LifecycleHooks: Send + Sync {
    /// Upstream `before_agent_start`: called once per submitted prompt, before
    /// the run's `agent_start`. Returning `Some(prompt)` replaces the system
    /// prompt for this run (upstream chains multiple handlers).
    async fn before_agent_start(&self, _prompt: &str, _system_prompt: &str) -> Option<String> {
        None
    }

    /// Full-fidelity `before_agent_start`: payload with images and tool
    /// names in, system prompt override and injected messages out. The
    /// default forwards to [`Self::before_agent_start`].
    async fn before_agent_start_run(
        &self,
        input: &BeforeAgentStartInput,
    ) -> BeforeAgentStartOutput {
        BeforeAgentStartOutput {
            system_prompt: self
                .before_agent_start(&input.prompt, &input.system_prompt)
                .await,
            messages: Vec::new(),
        }
    }

    /// Upstream `message_end`: an assistant message finished. Returning
    /// `Some(content)` replaces the message's content (same role only).
    async fn message_end(&self, _message: &AssistantMessage) -> Option<Vec<Content>> {
        None
    }

    /// Upstream `turn_end` boundary. `continue_run` guarantees one more
    /// provider request.
    async fn turn_end(&self, _turn: &TurnEndInfo) -> BoundaryResult {
        BoundaryResult::default()
    }

    /// Upstream `agent_before_settle` boundary: the run is about to settle.
    /// `continue_run` starts one more continuation run.
    async fn agent_before_settle(
        &self,
        _outcome: AgentActivityOutcome,
        _messages: &[Message],
    ) -> BoundaryResult {
        BoundaryResult::default()
    }

    /// Upstream `agent_settled` with the real `aborted` flag. The default
    /// forwards to [`Self::agent_settled`].
    async fn agent_settled_with(&self, _aborted: bool) {
        self.agent_settled().await;
    }

    /// Upstream `context_with_system`: the full transcript, system prompt
    /// first, is about to be sent. Returns the (possibly rewritten) system
    /// prompt and messages.
    async fn context_with_system(
        &self,
        system_prompt: &str,
        messages: Vec<Message>,
    ) -> (String, Vec<Message>) {
        (system_prompt.to_string(), messages)
    }

    /// Upstream `context`: called before each provider call. Returning a
    /// different list replaces the messages that request carries.
    async fn context(&self, messages: Vec<Message>) -> Vec<Message> {
        messages
    }

    /// Upstream `agent_settled`: the run really finished — no retry,
    /// compaction or queued continuation follows.
    async fn agent_settled(&self) {}

    /// Upstream `before_provider_request`: the request is about to be handed
    /// to the provider adapter. The returned payload is advisory until the
    /// Rust port grows a wire-payload seam (see
    /// `docs/LUM1432_EXTENSION_EVENTS.md`).
    async fn before_provider_request(&self, payload: serde_json::Value) -> serde_json::Value {
        payload
    }

    /// Upstream `before_provider_headers`: request headers were assembled.
    /// The returned map is advisory for the same reason as
    /// [`Self::before_provider_request`].
    async fn before_provider_headers(
        &self,
        headers: serde_json::Map<String, serde_json::Value>,
    ) -> serde_json::Map<String, serde_json::Value> {
        headers
    }

    /// Upstream `after_provider_response`: the provider call returned.
    /// `ok` is `true` when a stream was established; the Rust adapters do not
    /// surface the HTTP status yet, so the status the event carries is
    /// derived from this flag and documented as a gap.
    async fn after_provider_response(&self, _ok: bool) {}

    /// Whether [`Self::provider_stream_event`] has anyone to tell.
    ///
    /// Asked before every stream event so the loop does not serialize a
    /// delta nobody subscribed to.
    fn wants_provider_stream_events(&self) -> bool {
        false
    }

    /// Upstream `provider_stream_event`: one event of the provider's stream.
    ///
    /// Upstream hands over the raw provider event before normalisation. The
    /// `pi-ai` adapters here normalise internally and expose no raw events,
    /// so `event` is the normalised `AssistantMessageEvent` (`type`-tagged
    /// JSON); `provider`, `api` (wire spelling) and `model` identify the call.
    async fn provider_stream_event(
        &self,
        _provider: &str,
        _api: &str,
        _model: &str,
        _event: serde_json::Value,
    ) {
    }
}

/// Turn `custom_message` boundary entry drafts into user messages
/// (upstream commits them to the session context; the provider sees a
/// custom message as a user message). Other draft kinds need the session
/// store and are left to the host.
pub fn boundary_entries_to_messages(entries: &[serde_json::Value]) -> Vec<Message> {
    entries
        .iter()
        .filter(|entry| entry.get("type").and_then(|v| v.as_str()) == Some("custom_message"))
        .map(|entry| {
            let content = match entry.get("content") {
                Some(serde_json::Value::String(text)) => vec![Content::text(text.clone())],
                Some(serde_json::Value::Array(blocks)) => blocks
                    .iter()
                    .filter_map(|block| {
                        serde_json::from_value::<Content>(block.clone())
                            .ok()
                            .or_else(|| {
                                block
                                    .get("text")
                                    .and_then(|v| v.as_str())
                                    .map(Content::text)
                            })
                    })
                    .collect(),
                _ => Vec::new(),
            };
            Message {
                role: pi_protocol::Role::User,
                content,
                model: None,
            }
        })
        .collect()
}

/// Hook called before a tool executes.
///
/// Returning `BeforeToolCallDecision::Block` prevents the tool from running;
/// the loop emits an error tool result instead.
#[async_trait]
pub trait BeforeToolCall: Send + Sync {
    /// Inspect / block a tool call.
    async fn before_tool_call(&self, call: &ToolCall) -> BeforeToolCallDecision;

    /// Fallible variant (upstream: a throwing `beforeToolCall` becomes an
    /// error tool result instead of aborting the run). The loop always calls
    /// this method; `Err(message)` fails the call with `message` and does not
    /// execute it. The default forwards to [`Self::before_tool_call`].
    async fn try_before_tool_call(
        &self,
        call: &ToolCall,
    ) -> Result<BeforeToolCallDecision, String> {
        Ok(self.before_tool_call(call).await)
    }
}

/// Hook called after a tool executes. May rewrite the result before the
/// loop emits it.
#[async_trait]
pub trait AfterToolCall: Send + Sync {
    /// Mutate (or replace) a tool result.
    async fn after_tool_call(&self, result: &mut ToolResult);

    /// Same as [`Self::after_tool_call`], with access to the result-level
    /// `terminate` flag (upstream `AfterToolCallResult.terminate`, which
    /// overrides the tool's own value).
    ///
    /// The loop always calls this method; the default forwards to
    /// [`Self::after_tool_call`] and leaves `terminate` untouched.
    async fn after_tool_call_with_terminate(&self, result: &mut ToolResult, terminate: &mut bool) {
        let _ = terminate;
        self.after_tool_call(result).await;
    }

    /// Fallible variant that also sees the (validated) call. The hook may
    /// override `content`, `details`, `is_error` and `terminate`
    /// (upstream `AfterToolCallResult`). `Err(message)` replaces the result
    /// with an error tool result carrying `message` (upstream: a throwing
    /// `afterToolCall`). The loop always calls this method; the default
    /// forwards to [`Self::after_tool_call_with_terminate`].
    async fn try_after_tool_call(
        &self,
        call: &ToolCall,
        result: &mut ToolResult,
        terminate: &mut bool,
    ) -> Result<(), String> {
        let _ = call;
        self.after_tool_call_with_terminate(result, terminate).await;
        Ok(())
    }
}

/// Hook called before each assistant turn starts.
#[async_trait]
pub trait BeforeTurn: Send + Sync {
    /// Observe (or rewrite) the messages handed to the model.
    async fn before_turn(&self, messages: &mut Vec<Message>);
}

/// Hook called after each assistant turn finishes.
#[async_trait]
pub trait AfterTurn: Send + Sync {
    /// Observe the final assistant message.
    async fn after_turn(&self, message: &AssistantMessage);
}

/// Decision returned from [`BeforeToolCall::before_tool_call`].
#[derive(Debug, Clone, Default)]
pub struct BeforeToolCallDecision {
    /// True if the tool should be blocked.
    pub block: bool,
    /// Human-readable reason shown in the error tool result.
    pub reason: Option<String>,
    /// Hint that the loop should stop after this tool batch.
    ///
    /// Only honoured together with [`block`](Self::block), as upstream: a
    /// blocked call's error result carries `terminate`, and the batch stops
    /// when every finalized call in it requests termination
    /// (`agent-loop.ts` `prepareToolCall` / `shouldTerminateToolBatch`). An
    /// allowed call's termination comes from the tool's own
    /// [`ToolOutcome`](crate::tools::ToolOutcome) or the `after_tool_call`
    /// hook instead.
    pub terminate: bool,
    /// Replacement arguments for the call, when a hook patched them.
    ///
    /// Mirrors upstream's "mutate `event.input` in place" contract
    /// (`packages/coding-agent/src/core/extensions/types.ts`, `ToolCallEvent`)
    /// and the `agent-loop.ts` path that hands those arguments to the
    /// executor. `None` leaves the model's arguments untouched.
    pub input: Option<serde_json::Value>,
}

impl BeforeToolCallDecision {
    /// Allow the tool to execute.
    pub fn allow() -> Self {
        Self::default()
    }

    /// Block the tool from executing with the given reason.
    pub fn block(reason: impl Into<String>) -> Self {
        Self {
            block: true,
            reason: Some(reason.into()),
            terminate: false,
            input: None,
        }
    }

    /// Replace the arguments the executor receives.
    pub fn with_input(mut self, input: serde_json::Value) -> Self {
        self.input = Some(input);
        self
    }
}

// `ThinkingLevel` lives in `pi-protocol` so `pi-ai` can carry it on
// `SimpleStreamOptions::reasoning`; re-exported here so existing
// `pi_agent_core::hooks::ThinkingLevel` paths keep working.
pub use pi_protocol::{ParseThinkingLevelError, ThinkingLevel};

/// Owned context passed to [`ShouldStopHookFn`].
///
/// The agent loop clones the borrowed state into this struct before calling
/// the user callback, so the callback never has to outlive a borrow of the
/// loop's internal state. This is what keeps the signature
/// `Fn(ShouldStopAfterTurnContext) -> BoxFuture<'static, _>` honest.
///
/// `tool_results` is a list of `Message` rows with `Role::Tool` carrying the
/// `ToolResult` content block — i.e. the same wire shape as the TS
/// `ToolResultMessage` interface, expressed through Rust's existing
/// `Message`/`Content` enums.
#[derive(Debug, Clone)]
pub struct ShouldStopAfterTurnContext {
    /// The assistant message that completed the turn.
    pub message: AssistantMessage,
    /// Tool result messages passed to the preceding `turn_end` event.
    pub tool_results: Vec<Message>,
    /// Current agent context after the turn's assistant message and tool
    /// results have been appended.
    pub context: AgentContext,
    /// Messages this loop invocation will return if it exits at this
    /// point. Prompt runs include the initial prompt messages;
    /// continuation runs do not include pre-existing context messages.
    pub new_messages: Vec<Message>,
}

/// Owned context passed to [`PrepareHookFn`].
///
/// Same shape as [`ShouldStopAfterTurnContext`]; the TS side
/// `extends` the former. In Rust we keep them as separate concrete types
/// to avoid a hidden HRTB when the alias widens the future bound.
#[derive(Debug, Clone)]
pub struct PrepareNextTurnContext {
    /// The assistant message that completed the turn.
    pub message: AssistantMessage,
    /// Tool result messages passed to the preceding `turn_end` event.
    pub tool_results: Vec<Message>,
    /// Current agent context after the turn's assistant message and tool
    /// results have been appended.
    pub context: AgentContext,
    /// Messages this loop invocation will return if it exits at this
    /// point.
    pub new_messages: Vec<Message>,
}

impl From<ShouldStopAfterTurnContext> for PrepareNextTurnContext {
    fn from(value: ShouldStopAfterTurnContext) -> Self {
        Self {
            message: value.message,
            tool_results: value.tool_results,
            context: value.context,
            new_messages: value.new_messages,
        }
    }
}

/// What a `finish_turn` hook asks the loop to do (upstream
/// `FinishTurnDecision.action`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishTurnDecision {
    /// End the run after this turn (no steering / follow-up polling).
    End,
    /// Guarantee one more request even when the agent would otherwise stop.
    /// Ignored when tool calls, steering or follow-up messages already
    /// continue the run.
    Continue,
}

/// Owned context passed to [`PrepareRequestHookFn`] — upstream
/// `prepareRequest`'s `{ context, model, thinkingLevel }`.
#[derive(Debug, Clone)]
pub struct PrepareRequestContext {
    /// The context the next request would carry.
    pub context: AgentContext,
    /// Model of the next request.
    pub model: Model,
    /// Thinking level of the next request (`Off` when none is set).
    pub thinking_level: ThinkingLevel,
}

/// Replacement runtime state applied before the next provider request.
///
/// All fields are optional — `None` keeps the current value. Mirrors
/// `AgentLoopTurnUpdate` in `packages/agent/src/types.ts`.
#[derive(Debug, Clone, Default)]
pub struct AgentLoopTurnUpdate {
    /// Context for the next provider request.
    pub context: Option<AgentContext>,
    /// Model for the next provider request.
    pub model: Option<Model>,
    /// Thinking level for the next provider request.
    pub thinking_level: Option<ThinkingLevel>,
}

/// User-facing callback deciding whether the agent loop exits after the
/// most recent turn.
///
/// The `BoxFuture<'static, _>` return type is owned (no HRTB) — the loop
/// clones borrowed state into a [`ShouldStopAfterTurnContext`] before
/// calling this closure, so the returned future does not need to borrow
/// from the loop.
pub type ShouldStopHookFn =
    Arc<dyn Fn(ShouldStopAfterTurnContext) -> BoxFuture<'static, bool> + Send + Sync>;

/// User-facing callback mutating the loop state before the next turn.
///
/// Same lifetime story as [`ShouldStopHookFn`]: the loop hands the
/// callback an owned [`PrepareNextTurnContext`], so the returned future
/// never borrows from the loop.
pub type PrepareHookFn = Arc<
    dyn Fn(PrepareNextTurnContext) -> BoxFuture<'static, Option<AgentLoopTurnUpdate>> + Send + Sync,
>;

/// Upstream `finishTurn`: evaluated after the turn's messages are final and
/// **before** `turn_end`. The decision is ignored for an errored or aborted
/// turn (the hook still runs). Coexists with `should_stop_after_turn`.
pub type FinishTurnHookFn = Arc<
    dyn Fn(ShouldStopAfterTurnContext) -> BoxFuture<'static, Option<FinishTurnDecision>>
        + Send
        + Sync,
>;

/// Upstream `prepareRequest`: runs right before each provider request and may
/// replace the context, model and thinking level for it (and the turns that
/// follow, as upstream persists the update).
pub type PrepareRequestHookFn = Arc<
    dyn Fn(PrepareRequestContext) -> BoxFuture<'static, Option<AgentLoopTurnUpdate>> + Send + Sync,
>;

/// Adapter that stores optional `should_stop_after_turn` and
/// `prepare_next_turn` callbacks and forwards to them when invoked.
///
/// `AgentHookAdapter` is the seam between [`AgentOptions`] and
/// [`AgentLoop`](crate::AgentLoop): the `Agent` constructs one from
/// `AgentOptions`, then hands it to the loop. Each `invoke_*` method
/// returns the hook's decision when a hook is registered, otherwise the
/// loop's default — `false` for `should_stop_after_turn` and `None` for
/// `prepare_next_turn`.
#[derive(Default, Clone)]
pub struct AgentHookAdapter {
    /// Optional `should_stop_after_turn` callback.
    pub should_stop_after_turn: Option<ShouldStopHookFn>,
    /// Optional `prepare_next_turn` callback.
    pub prepare_next_turn: Option<PrepareHookFn>,
    /// Optional `finish_turn` hook (upstream `finishTurn`).
    pub finish_turn: Option<FinishTurnHookFn>,
    /// Optional `prepare_request` hook (upstream `prepareRequest`).
    pub prepare_request: Option<PrepareRequestHookFn>,
    /// Optional `before_tool_call` hook. When unset the loop allows every
    /// tool call.
    pub before_tool_call: Option<Arc<dyn BeforeToolCall>>,
    /// Optional `after_tool_call` hook. When unset the loop emits the
    /// executor's result unchanged.
    pub after_tool_call: Option<Arc<dyn AfterToolCall>>,
    /// Optional async lifecycle hooks for the extension events that fire
    /// inside a run (`context`, `before_agent_start`, …). When unset every
    /// point is a no-op.
    pub lifecycle: Option<Arc<dyn LifecycleHooks>>,
}

impl std::fmt::Debug for AgentHookAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentHookAdapter")
            .field(
                "should_stop_after_turn",
                &self.should_stop_after_turn.as_ref().map(|_| "…"),
            )
            .field(
                "prepare_next_turn",
                &self.prepare_next_turn.as_ref().map(|_| "…"),
            )
            .field("finish_turn", &self.finish_turn.as_ref().map(|_| "…"))
            .field(
                "prepare_request",
                &self.prepare_request.as_ref().map(|_| "…"),
            )
            .field(
                "before_tool_call",
                &self.before_tool_call.as_ref().map(|_| "…"),
            )
            .field(
                "after_tool_call",
                &self.after_tool_call.as_ref().map(|_| "…"),
            )
            .field("lifecycle", &self.lifecycle.as_ref().map(|_| "…"))
            .finish()
    }
}

impl AgentHookAdapter {
    /// Construct an empty adapter with no hooks registered.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a `should_stop_after_turn` callback.
    pub fn with_should_stop_after_turn(mut self, hook: ShouldStopHookFn) -> Self {
        self.should_stop_after_turn = Some(hook);
        self
    }

    /// Register a `prepare_next_turn` callback.
    pub fn with_prepare_next_turn(mut self, hook: PrepareHookFn) -> Self {
        self.prepare_next_turn = Some(hook);
        self
    }

    /// Register a `finish_turn` hook.
    pub fn with_finish_turn(mut self, hook: FinishTurnHookFn) -> Self {
        self.finish_turn = Some(hook);
        self
    }

    /// Register a `prepare_request` hook.
    pub fn with_prepare_request(mut self, hook: PrepareRequestHookFn) -> Self {
        self.prepare_request = Some(hook);
        self
    }

    /// Register a `before_tool_call` hook.
    pub fn with_before_tool_call(mut self, hook: Arc<dyn BeforeToolCall>) -> Self {
        self.before_tool_call = Some(hook);
        self
    }

    /// Register an `after_tool_call` hook.
    pub fn with_after_tool_call(mut self, hook: Arc<dyn AfterToolCall>) -> Self {
        self.after_tool_call = Some(hook);
        self
    }

    /// Register the async lifecycle hooks.
    pub fn with_lifecycle(mut self, hook: Arc<dyn LifecycleHooks>) -> Self {
        self.lifecycle = Some(hook);
        self
    }

    /// Invoke the registered `should_stop_after_turn` hook, or return
    /// `false` when no hook is registered.
    pub async fn invoke_should_stop(&self, ctx: ShouldStopAfterTurnContext) -> bool {
        match &self.should_stop_after_turn {
            Some(hook) => hook(ctx).await,
            None => false,
        }
    }

    /// Invoke the registered `prepare_next_turn` hook, or return `None`
    /// when no hook is registered.
    pub async fn invoke_prepare_next_turn(
        &self,
        ctx: PrepareNextTurnContext,
    ) -> Option<AgentLoopTurnUpdate> {
        match &self.prepare_next_turn {
            Some(hook) => hook(ctx).await,
            None => None,
        }
    }

    /// Invoke the registered `finish_turn` hook.
    pub async fn invoke_finish_turn(
        &self,
        ctx: ShouldStopAfterTurnContext,
    ) -> Option<FinishTurnDecision> {
        match &self.finish_turn {
            Some(hook) => hook(ctx).await,
            None => None,
        }
    }

    /// Invoke the registered `prepare_request` hook.
    pub async fn invoke_prepare_request(
        &self,
        ctx: PrepareRequestContext,
    ) -> Option<AgentLoopTurnUpdate> {
        match &self.prepare_request {
            Some(hook) => hook(ctx).await,
            None => None,
        }
    }

    /// Invoke the registered `before_tool_call` hook, or allow the call
    /// when no hook is registered.
    pub async fn invoke_before_tool_call(&self, call: &ToolCall) -> BeforeToolCallDecision {
        match &self.before_tool_call {
            Some(hook) => hook.before_tool_call(call).await,
            None => BeforeToolCallDecision::allow(),
        }
    }

    /// Fallible [`Self::invoke_before_tool_call`]: a hook failure is returned
    /// as `Err` so the loop can turn it into an error tool result.
    pub async fn try_invoke_before_tool_call(
        &self,
        call: &ToolCall,
    ) -> Result<BeforeToolCallDecision, String> {
        match &self.before_tool_call {
            Some(hook) => hook.try_before_tool_call(call).await,
            None => Ok(BeforeToolCallDecision::allow()),
        }
    }

    /// Invoke the registered `after_tool_call` hook. When no hook is
    /// registered the result is left untouched.
    pub async fn invoke_after_tool_call(&self, result: &mut ToolResult) {
        if let Some(hook) = &self.after_tool_call {
            hook.after_tool_call(result).await;
        }
    }

    /// Invoke the registered `after_tool_call` hook with access to the
    /// result-level `terminate` flag. When no hook is registered both are
    /// left untouched.
    pub async fn invoke_after_tool_call_with_terminate(
        &self,
        result: &mut ToolResult,
        terminate: &mut bool,
    ) {
        if let Some(hook) = &self.after_tool_call {
            hook.after_tool_call_with_terminate(result, terminate).await;
        }
    }

    /// Fallible variant that also hands the hook the validated call.
    pub async fn try_invoke_after_tool_call(
        &self,
        call: &ToolCall,
        result: &mut ToolResult,
        terminate: &mut bool,
    ) -> Result<(), String> {
        match &self.after_tool_call {
            Some(hook) => hook.try_after_tool_call(call, result, terminate).await,
            None => Ok(()),
        }
    }

    /// Invoke the registered [`LifecycleHooks::before_agent_start`], or
    /// return `None` when no lifecycle hook is registered.
    pub async fn invoke_before_agent_start(
        &self,
        prompt: &str,
        system_prompt: &str,
    ) -> Option<String> {
        match &self.lifecycle {
            Some(hook) => hook.before_agent_start(prompt, system_prompt).await,
            None => None,
        }
    }

    /// Invoke [`LifecycleHooks::before_agent_start_run`], or return an empty
    /// answer when no lifecycle hook is registered.
    pub async fn invoke_before_agent_start_run(
        &self,
        input: &BeforeAgentStartInput,
    ) -> BeforeAgentStartOutput {
        match &self.lifecycle {
            Some(hook) => hook.before_agent_start_run(input).await,
            None => BeforeAgentStartOutput::default(),
        }
    }

    /// Invoke [`LifecycleHooks::message_end`].
    pub async fn invoke_message_end(&self, message: &AssistantMessage) -> Option<Vec<Content>> {
        match &self.lifecycle {
            Some(hook) => hook.message_end(message).await,
            None => None,
        }
    }

    /// Invoke [`LifecycleHooks::turn_end`].
    pub async fn invoke_turn_end(&self, turn: &TurnEndInfo) -> BoundaryResult {
        match &self.lifecycle {
            Some(hook) => hook.turn_end(turn).await,
            None => BoundaryResult::default(),
        }
    }

    /// Invoke [`LifecycleHooks::agent_before_settle`].
    pub async fn invoke_agent_before_settle(
        &self,
        outcome: AgentActivityOutcome,
        messages: &[Message],
    ) -> BoundaryResult {
        match &self.lifecycle {
            Some(hook) => hook.agent_before_settle(outcome, messages).await,
            None => BoundaryResult::default(),
        }
    }

    /// Invoke [`LifecycleHooks::agent_settled_with`].
    pub async fn invoke_agent_settled_with(&self, aborted: bool) {
        if let Some(hook) = &self.lifecycle {
            hook.agent_settled_with(aborted).await;
        }
    }

    /// Invoke [`LifecycleHooks::context_with_system`], or pass through.
    pub async fn invoke_context_with_system(
        &self,
        system_prompt: &str,
        messages: Vec<Message>,
    ) -> (String, Vec<Message>) {
        match &self.lifecycle {
            Some(hook) => hook.context_with_system(system_prompt, messages).await,
            None => (system_prompt.to_string(), messages),
        }
    }

    /// Invoke the registered [`LifecycleHooks::context`], or return the
    /// messages unchanged when no lifecycle hook is registered.
    pub async fn invoke_context(&self, messages: Vec<Message>) -> Vec<Message> {
        match &self.lifecycle {
            Some(hook) => hook.context(messages).await,
            None => messages,
        }
    }

    /// Invoke the registered [`LifecycleHooks::agent_settled`].
    pub async fn invoke_agent_settled(&self) {
        if let Some(hook) = &self.lifecycle {
            hook.agent_settled().await;
        }
    }

    /// Whether a lifecycle hook set is registered at all.
    ///
    /// The provider call builds a JSON payload of the whole conversation for
    /// [`AgentHookAdapter::invoke_before_provider_request`]; with no hook
    /// registered the payload is returned unchanged, so building it is pure
    /// cost. Callers use this to skip the build, not the invoke.
    pub fn has_lifecycle(&self) -> bool {
        self.lifecycle.is_some()
    }

    /// Invoke the registered [`LifecycleHooks::before_provider_request`], or
    /// return the payload unchanged when no lifecycle hook is registered.
    pub async fn invoke_before_provider_request(
        &self,
        payload: serde_json::Value,
    ) -> serde_json::Value {
        match &self.lifecycle {
            Some(hook) => hook.before_provider_request(payload).await,
            None => payload,
        }
    }

    /// Invoke the registered [`LifecycleHooks::before_provider_headers`], or
    /// return the map unchanged when no lifecycle hook is registered.
    pub async fn invoke_before_provider_headers(
        &self,
        headers: serde_json::Map<String, serde_json::Value>,
    ) -> serde_json::Map<String, serde_json::Value> {
        match &self.lifecycle {
            Some(hook) => hook.before_provider_headers(headers).await,
            None => headers,
        }
    }

    /// Invoke the registered [`LifecycleHooks::after_provider_response`].
    pub async fn invoke_after_provider_response(&self, ok: bool) {
        if let Some(hook) = &self.lifecycle {
            hook.after_provider_response(ok).await;
        }
    }

    /// Invoke the registered [`LifecycleHooks::provider_stream_event`] for one
    /// stream event, serializing it only when a handler wants it.
    pub async fn invoke_provider_stream_event(
        &self,
        model: &pi_protocol::Model,
        event: &pi_protocol::AssistantMessageEvent,
    ) {
        let Some(hook) = &self.lifecycle else {
            return;
        };
        if !hook.wants_provider_stream_events() {
            return;
        }
        let Ok(value) = serde_json::to_value(event) else {
            return;
        };
        hook.provider_stream_event(&model.provider.0, model.api.api_id(), &model.id, value)
            .await;
    }
}
