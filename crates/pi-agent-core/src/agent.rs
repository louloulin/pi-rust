//! High-level `Agent` facade. Mirrors the `Agent` class exported from
//! `packages/agent/src/agent.ts`.

use parking_lot::Mutex;
use pi_ai::stream::SharedStreamFn;
use pi_protocol::{Content, Message, Model, ToolExecutionMode};
use pi_telemetry::TelemetryContext;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::agent_loop::{
    queue_update_event, AgentError, AgentLoop, EventObserver, RunStart, TurnOutcome,
};
use crate::events::AgentEvent;
use crate::hooks::{
    boundary_entries_to_messages, AgentHookAdapter, BeforeAgentStartInput, BeforeAgentStartOutput,
    PrepareHookFn, ShouldStopHookFn,
};
use crate::queue::{AgentQueues, MessageQueue, QueueMode};
use crate::retry::{RetryControl, RetryPolicy};
use crate::state::{AgentConfig, AgentRunStatus, AgentState};
use crate::tools::ToolExecutor;

/// User-facing options for constructing an [`Agent`].
///
/// Mirrors `AgentOptions` from `packages/agent/src/agent.ts`.
#[derive(Clone)]
pub struct AgentOptions {
    /// Default model the agent picks when none is supplied at call time.
    pub model: Model,
    /// Streaming implementation. `Models::stream_simple` from `pi-ai`
    /// satisfies this.
    pub stream_fn: SharedStreamFn,
    /// System prompt prepended to every turn.
    pub system_prompt: String,
    /// Optional `should_stop_after_turn` callback. When unset, the loop
    /// uses its default (`false`).
    pub should_stop_after_turn: Option<ShouldStopHookFn>,
    /// Optional `prepare_next_turn` callback. When unset, the loop uses
    /// its default (`None`).
    pub prepare_next_turn: Option<PrepareHookFn>,
    /// Optional tool executor. When set, the loop advertises its definitions
    /// to the model and dispatches tool calls to it.
    pub tool_executor: Option<Arc<dyn ToolExecutor>>,
    /// How a tool batch without any `Sequential` tool is dispatched.
    /// Defaults to [`ToolExecutionMode::Parallel`], matching the upstream
    /// `AgentLoopConfig.toolExecution` default; set it to
    /// [`ToolExecutionMode::Sequential`] to force one call at a time.
    pub tool_execution: ToolExecutionMode,
    /// Optional telemetry context. When set, the loop emits one span per run,
    /// turn, provider request and tool execution. `None` records nothing.
    pub telemetry: Option<Arc<dyn TelemetryContext>>,
    /// Agent-level retry budget for the assistant call. Defaults to
    /// [`RetryPolicy::default`] — the upstream `settings.retry` defaults
    /// (enabled, 3 retries, 2 s base, 60 s cap).
    pub retry: RetryPolicy,
    /// Handle a host uses to cancel an in-flight retry without ending the
    /// turn (`abort_retry`). `None` leaves the retry loop uncancellable
    /// apart from the turn's own signal.
    pub retry_control: Option<Arc<RetryControl>>,
    /// Optional async lifecycle hooks for the extension events that fire
    /// inside a run (`context`, `before_agent_start`, …).
    pub lifecycle: Option<Arc<dyn crate::hooks::LifecycleHooks>>,
    /// Optional hook consulted before every tool execution. When set the
    /// loop hands the call to it and only dispatches when the decision
    /// allows (`BeforeToolCallDecision::block == false`). The hook may
    /// also rewrite the call's `input`; the executor receives the
    /// patched arguments.
    pub before_tool_call: Option<Arc<dyn crate::hooks::BeforeToolCall>>,
    /// Optional hook consulted after every tool execution. The hook may
    /// rewrite the [`ToolResult`](pi_protocol::ToolResult) in place
    /// before the loop emits it to the model.
    pub after_tool_call: Option<Arc<dyn crate::hooks::AfterToolCall>>,
}

impl std::fmt::Debug for AgentOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentOptions")
            .field("model", &self.model)
            .field("stream_fn", &"<dyn StreamFn>")
            .field("system_prompt", &self.system_prompt)
            .field(
                "should_stop_after_turn",
                &self.should_stop_after_turn.as_ref().map(|_| "…"),
            )
            .field(
                "prepare_next_turn",
                &self.prepare_next_turn.as_ref().map(|_| "…"),
            )
            .field("tool_executor", &self.tool_executor.as_ref().map(|_| "…"))
            .field("tool_execution", &self.tool_execution)
            .field("telemetry", &self.telemetry.as_ref().map(|_| "…"))
            .field("retry", &self.retry)
            .field("lifecycle", &self.lifecycle.as_ref().map(|_| "…"))
            .field(
                "before_tool_call",
                &self.before_tool_call.as_ref().map(|_| "…"),
            )
            .field(
                "after_tool_call",
                &self.after_tool_call.as_ref().map(|_| "…"),
            )
            .finish()
    }
}

impl AgentOptions {
    /// Construct options with only the required fields filled in.
    pub fn new(model: Model, stream_fn: SharedStreamFn, system_prompt: impl Into<String>) -> Self {
        Self {
            model,
            stream_fn,
            system_prompt: system_prompt.into(),
            should_stop_after_turn: None,
            prepare_next_turn: None,
            tool_executor: None,
            tool_execution: ToolExecutionMode::Parallel,
            telemetry: None,
            retry: RetryPolicy::default(),
            retry_control: None,
            lifecycle: None,
            before_tool_call: None,
            after_tool_call: None,
        }
    }

    /// Builder-style setter for [`retry`](Self::retry).
    ///
    /// [`RetryPolicy::disabled`] turns the agent-level retry loop off,
    /// matching `settings.retry.enabled: false` upstream.
    pub fn with_retry_policy(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// Builder-style setter for [`retry_control`](Self::retry_control).
    pub fn with_retry_control(mut self, control: Arc<RetryControl>) -> Self {
        self.retry_control = Some(control);
        self
    }

    /// Builder-style setter for [`telemetry`](Self::telemetry).
    pub fn with_telemetry(mut self, telemetry: Arc<dyn TelemetryContext>) -> Self {
        self.telemetry = Some(telemetry);
        self
    }

    /// Builder-style setter for [`should_stop_after_turn`](Self::should_stop_after_turn).
    pub fn with_should_stop_after_turn(mut self, hook: ShouldStopHookFn) -> Self {
        self.should_stop_after_turn = Some(hook);
        self
    }

    /// Builder-style setter for [`prepare_next_turn`](Self::prepare_next_turn).
    pub fn with_prepare_next_turn(mut self, hook: PrepareHookFn) -> Self {
        self.prepare_next_turn = Some(hook);
        self
    }

    /// Builder-style setter for [`tool_executor`](Self::tool_executor).
    pub fn with_tool_executor(mut self, executor: Arc<dyn ToolExecutor>) -> Self {
        self.tool_executor = Some(executor);
        self
    }

    /// Builder-style setter for [`tool_execution`](Self::tool_execution).
    ///
    /// [`ToolExecutionMode::Sequential`] serializes every tool batch, which
    /// is the escape hatch for hosts whose tools cannot be run concurrently.
    pub fn with_tool_execution(mut self, mode: ToolExecutionMode) -> Self {
        self.tool_execution = mode;
        self
    }

    /// Builder-style setter for [`lifecycle`](Self::lifecycle).
    ///
    /// The JS extension runtime is installed this way: `pi-coding-agent`
    /// builds its `LifecycleHooks` implementation after the agent exists (the
    /// runtime comes from the extension load pass), so it can also assign
    /// [`Agent::hooks_mut`]`().lifecycle` directly.
    pub fn with_lifecycle(mut self, hook: Arc<dyn crate::hooks::LifecycleHooks>) -> Self {
        self.lifecycle = Some(hook);
        self
    }

    /// Builder-style setter for [`before_tool_call`](Self::before_tool_call).
    pub fn with_before_tool_call(mut self, hook: Arc<dyn crate::hooks::BeforeToolCall>) -> Self {
        self.before_tool_call = Some(hook);
        self
    }

    /// Builder-style setter for [`after_tool_call`](Self::after_tool_call).
    pub fn with_after_tool_call(mut self, hook: Arc<dyn crate::hooks::AfterToolCall>) -> Self {
        self.after_tool_call = Some(hook);
        self
    }

    /// Build the [`AgentHookAdapter`] the [`AgentLoop`] consumes.
    pub(crate) fn hook_adapter(&self) -> AgentHookAdapter {
        let mut adapter = AgentHookAdapter::new();
        adapter.should_stop_after_turn = self.should_stop_after_turn.clone();
        adapter.prepare_next_turn = self.prepare_next_turn.clone();
        adapter.lifecycle = self.lifecycle.clone();
        adapter.before_tool_call = self.before_tool_call.clone();
        adapter.after_tool_call = self.after_tool_call.clone();
        adapter
    }
}

/// Subscriber handle — every `subscribe()` call returns one and every
/// event is fanned out to all live subscribers.
pub type SubscriberSender = mpsc::UnboundedSender<AgentEvent>;

/// User-facing agent handle.
pub struct Agent {
    inner: AgentLoop,
    queue: MessageQueue,
    /// Shared sink for events fanned out from the loop's observer
    /// hook. New senders registered via [`Agent::subscribe`] are added
    /// here; subscribers that fall behind stay in lockstep with the
    /// loop because the observer is synchronous (no awaits between
    /// events).
    subscribers: Arc<Mutex<Vec<SubscriberSender>>>,
    /// System prompt the agent was constructed with.
    ///
    /// Upstream `before_agent_start` replaces the system prompt for one run
    /// and resets to the base prompt on the next
    /// (`packages/coding-agent/src/core/agent-session.ts:1285`); keeping the
    /// base here is what makes that reset possible without the host having to
    /// re-supply it.
    base_system_prompt: String,
}

impl Agent {
    /// Construct an agent from [`AgentOptions`].
    pub fn new(options: AgentOptions) -> Self {
        let state = AgentState {
            system_prompt: options.system_prompt.clone(),
            messages: Vec::new(),
            model_override: None,
            // No allowlist until the host narrows one: a fresh agent sees
            // every tool its executor defines.
            active_tools: None,
            ..AgentState::default()
        };
        let config = AgentConfig {
            stream_fn: options.stream_fn.clone(),
            model: options.model.clone(),
            tool_executor: options.tool_executor.clone(),
            tool_execution: options.tool_execution,
            telemetry: options.telemetry.clone(),
            retry: options.retry,
            retry_control: options.retry_control.clone(),
        };
        let hooks = options.hook_adapter();
        let subscribers: Arc<Mutex<Vec<SubscriberSender>>> = Arc::new(Mutex::new(Vec::new()));
        let inner = AgentLoop::new(config, state, hooks);
        // A message steered through the shared queue handle — from this
        // agent or from another task while a run holds it — is announced to
        // every subscriber, like upstream's `_emitQueueUpdate`.
        let notify = subscribers.clone();
        inner
            .queues()
            .set_notifier(Some(Arc::new(move |steering, follow_up| {
                emit_to(&notify, queue_update_event(steering, follow_up));
            })));
        Self {
            inner,
            queue: MessageQueue::new(QueueMode::default()),
            subscribers,
            base_system_prompt: options.system_prompt.clone(),
        }
    }

    /// Subscribe to agent events.
    ///
    /// Every subscriber receives every event — the TUI and any
    /// extension bridge share the same fan-out. Subscribers whose
    /// channel is closed are pruned by the fan-out loop the next time
    /// an event is emitted.
    pub fn subscribe(&self) -> mpsc::UnboundedReceiver<AgentEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.subscribers.lock().push(tx);
        rx
    }

    /// Subscribe with an async callback (upstream `subscribe(listener)`,
    /// whose listeners are awaited).
    ///
    /// A background task feeds every event to `listener` **in order**, awaiting
    /// each call before the next. The loop itself does not wait for the
    /// listener (its observer is synchronous), so a slow listener lags behind
    /// instead of stalling the run; await the returned handle after the agent
    /// is dropped to drain it, or abort it to unsubscribe. Requires a tokio
    /// runtime; not available on `wasm32`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn subscribe_async<F, Fut>(&self, listener: F) -> tokio::task::JoinHandle<()>
    where
        F: Fn(AgentEvent) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let mut rx = self.subscribe();
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                listener(event).await;
            }
        })
    }

    /// Borrow the underlying [`AgentLoop`]. Stage 2 unit tests use this
    /// to drive scripted prompts without going through the queue.
    pub fn loop_ref(&self) -> &AgentLoop {
        &self.inner
    }

    /// Mutable borrow of the underlying [`AgentLoop`].
    pub fn loop_mut(&mut self) -> &mut AgentLoop {
        &mut self.inner
    }

    /// Cooperative cancellation handle for the running turn.
    pub fn cancellation_token(&self) -> CancellationToken {
        self.inner.cancellation_token()
    }

    /// Replace the retry policy of the running loop.
    ///
    /// Unlike [`with_retry_policy`](Self::with_retry_policy) this takes
    /// effect on the next turn, which is what a host toggling
    /// `set_auto_retry` needs: the loop rebuilds its [`LoopConfig`] from
    /// this configuration on every run.
    pub fn set_retry_policy(&mut self, retry: RetryPolicy) {
        self.inner.set_retry_policy(retry);
    }

    /// Handle for cancelling an in-flight retry without ending the turn.
    /// `None` unless one was installed.
    pub fn retry_control(&self) -> Option<&Arc<RetryControl>> {
        self.inner.retry_control()
    }

    /// Install the handle a host cancels to abort a running turn. Cancelling
    /// it stops the in-flight provider stream and the active tool batch.
    pub fn set_cancellation_token(&mut self, signal: CancellationToken) {
        self.inner.set_cancellation_token(signal);
    }

    /// Borrow the [`AgentHookAdapter`] driving this agent's hooks.
    pub fn hooks(&self) -> &AgentHookAdapter {
        self.inner.hooks()
    }

    /// Mutable borrow of the hook adapter — tests use this to swap
    /// hooks in mid-run.
    /// Swap the tool executor the loop dispatches through.
    ///
    /// Exists for one caller: `/reload` rebuilding the extension host has to
    /// replace the executor that carries the extension-registered tools
    /// (`ExtensionLoadOutcome::executor`), and the builder-style
    /// [`Self::with_tool_executor`] only runs before the first turn.
    ///
    /// Takes effect on the **next** tool batch: a batch already collected
    /// its executor when the loop started it, so a reload mid-batch cannot
    /// swap tools under a call that is already running. The driver runs
    /// `/reload` from the frame loop, which only ticks between inputs, so
    /// there is no batch in flight to begin with.
    pub fn set_tool_executor(&mut self, executor: Arc<dyn ToolExecutor>) {
        self.inner.config_mut().tool_executor = Some(executor);
    }

    /// The executor the loop would dispatch through right now.
    pub fn tool_executor(&self) -> Option<&Arc<dyn ToolExecutor>> {
        self.inner.config().tool_executor.as_ref()
    }

    /// Mutable access to the lifecycle hook adapter.
    pub fn hooks_mut(&mut self) -> &mut AgentHookAdapter {
        self.inner.hooks_mut()
    }

    /// Active model — the one the loop will dispatch to on the next
    /// turn unless overridden via [`Agent::set_model_override`].
    pub fn model(&self) -> &Model {
        &self.inner.config().model
    }

    /// Mutable borrow of the configured model. Used by the
    /// `/model` slash command to swap the active model.
    pub fn set_model(&mut self, model: Model) {
        self.inner.config_mut().model = model;
    }

    /// The session thinking level applied to the next provider call.
    ///
    /// `None` until [`Agent::set_thinking_level`] is called; the session
    /// layer seeds it from the persisted `defaultThinkingLevel`.
    pub fn thinking_level(&self) -> Option<crate::hooks::ThinkingLevel> {
        self.inner.thinking_level()
    }

    /// Set the thinking level every following turn requests from the
    /// provider. Backs `app.thinking.cycle`, `/thinking` and the
    /// `app.thinking.save` chord (upstream `AgentSession::setThinkingLevel`).
    pub fn set_thinking_level(&mut self, level: crate::hooks::ThinkingLevel) {
        self.inner.set_thinking_level(level);
    }

    /// Set a per-turn model override. Pass `None` to clear.
    pub fn set_model_override(&mut self, model: Option<Model>) {
        self.inner.state_mut().model_override = model;
    }

    /// Mutable borrow of the inner state — used by tests and by the
    /// session layer to inspect / mutate the message log.
    pub fn state_mut(&mut self) -> &mut AgentState {
        self.inner.state_mut()
    }

    /// Immutable borrow of the inner state.
    pub fn state(&self) -> &AgentState {
        self.inner.state()
    }
    /// The tool names the model can call right now — what
    /// `pi.getActiveTools()` reports.
    ///
    /// On the agent and not only on [`AgentState`] because resolving the
    /// allowlist needs the config as well as the state, and a caller holding
    /// an `Agent` owns both.
    pub fn active_tool_names(&self) -> Vec<String> {
        self.state().active_tool_names(self.inner.config())
    }

    /// Narrow the tool allowlist — `pi.setActiveTools(names)`.
    ///
    /// `&mut self` rather than interior mutability on purpose: the caller
    /// that narrows the list is the interactive loop, which already holds
    /// the agent behind a lock, and a `&mut` here makes it impossible for
    /// the change to race a turn already reading the list. An extension
    /// reaches this through the session bridge's queue, never directly.
    pub fn set_active_tools(&mut self, names: Vec<String>) {
        self.inner.state_mut().set_active_tools(names);
    }

    /// Borrow the message queue (used by tests to inspect queued
    /// messages between turns).
    /// Mutable borrow of the pending-message queue.
    ///
    /// The counterpart of [`Self::queue`], and the reason the queue is
    /// reachable mutably at all: a caller that steers a message into a
    /// *running* agent has no `&mut Agent` to offer, because the run holds
    /// it, and the queue is the one piece of the agent a run does not.
    pub fn queue_mut(&mut self) -> &mut MessageQueue {
        &mut self.queue
    }

    /// The messages queued for the next turn, read-only.
    ///
    /// The counterpart of [`Self::queue_mut`], for a caller that steers a
    /// message into a *running* agent: the run holds the `&mut Agent`, so
    /// the queue is the one piece of the agent a run does not, and both
    /// accessors exist for that reason.
    pub fn queue(&self) -> &MessageQueue {
        &self.queue
    }

    /// Replace the base system prompt (and the live one).
    ///
    /// Used by a host that re-reads the resources the prompt is built from
    /// (`/reload`: skills, context files); the next run starts from this
    /// prompt, and `before_agent_start` overrides still apply on top of it.
    pub fn set_system_prompt(&mut self, prompt: impl Into<String>) {
        let prompt = prompt.into();
        self.inner.state_mut().system_prompt = prompt.clone();
        self.base_system_prompt = prompt;
    }

    /// Shared handle to the steering / follow-up queues the loop polls while
    /// a run is live.
    ///
    /// Clone it **before** starting a run: the run holds `&mut Agent`, and
    /// the handle is how another task steers into it. Pushing through the
    /// handle emits [`AgentEvent::QueueUpdate`] to every subscriber.
    pub fn queues(&self) -> AgentQueues {
        self.inner.queues().clone()
    }

    /// Queue a message to be injected at the next turn boundary — after the
    /// current assistant turn and its tool calls finish, even when more tool
    /// calls follow (upstream `Agent.steer`).
    pub fn steer(&self, message: Message) {
        self.inner.queues().steer(message);
    }

    /// Queue a message to run only after the agent would otherwise stop
    /// (upstream `Agent.followUp`).
    pub fn follow_up(&self, message: Message) {
        self.inner.queues().follow_up(message);
    }

    /// Remove every queued steering message.
    pub fn clear_steering_queue(&self) {
        self.inner.queues().clear_steering();
    }

    /// Remove every queued follow-up message.
    pub fn clear_follow_up_queue(&self) {
        self.inner.queues().clear_follow_up();
    }

    /// Remove every queued steering and follow-up message.
    pub fn clear_all_queues(&self) {
        self.inner.queues().clear_all();
    }

    /// True when either run-time queue still holds a message.
    pub fn has_queued_messages(&self) -> bool {
        self.inner.queues().has_queued()
    }

    /// The messages the next turn would receive, without consuming them
    /// (upstream `peekQueuedMessages`).
    pub fn peek_queued_messages(&self) -> Vec<Message> {
        self.inner.queues().peek()
    }

    /// How queued steering messages are drained. Defaults to
    /// [`QueueMode::OneAtATime`], the upstream default.
    pub fn steering_mode(&self) -> QueueMode {
        self.inner.queues().steering_mode()
    }

    /// Set how queued steering messages are drained.
    pub fn set_steering_mode(&self, mode: QueueMode) {
        self.inner.queues().set_steering_mode(mode);
    }

    /// How queued follow-up messages are drained. Defaults to
    /// [`QueueMode::OneAtATime`], the upstream default.
    pub fn follow_up_mode(&self) -> QueueMode {
        self.inner.queues().follow_up_mode()
    }

    /// Set how queued follow-up messages are drained.
    pub fn set_follow_up_mode(&self, mode: QueueMode) {
        self.inner.queues().set_follow_up_mode(mode);
    }

    /// Shared live run status (`is_streaming`, `streaming_message`,
    /// `pending_tool_calls`, `error_message`), readable while a run holds
    /// the agent. Clone it before starting the run.
    pub fn run_status(&self) -> Arc<Mutex<AgentRunStatus>> {
        self.inner.run_status()
    }

    /// Clear the conversation, the runtime status and every queue (upstream
    /// `Agent.reset`). The system prompt, model, tools and hooks stay.
    ///
    /// A run borrows the agent mutably, so this cannot race one.
    pub fn reset(&mut self) {
        let state = self.inner.state_mut();
        state.messages.clear();
        state.is_streaming = false;
        state.streaming_message = None;
        state.pending_tool_calls.clear();
        state.error_message = None;
        *self.inner.run_status().lock() = AgentRunStatus::default();
        self.queue.clear();
        self.inner.queues().clear_all();
    }

    /// Continue from the current transcript (upstream `Agent.continue`).
    ///
    /// * The last message is a user or tool-result message: run one more
    ///   turn from the context as is — e.g. to retry after a failed turn.
    /// * The last message is an assistant message: deliver queued steering
    ///   messages (else queued follow-ups) as the next prompt; with nothing
    ///   queued this is an error, because a provider rejects a request that
    ///   ends on an assistant message.
    /// * An empty transcript is an error.
    ///
    /// Provider failures are reported like [`Agent::prompt`] reports them.
    pub async fn continue_run(&mut self) -> Result<(), AgentError> {
        let messages = &self.inner.state().messages;
        let Some(last) = messages.last() else {
            return Err(AgentError::InvalidState(
                "No messages to continue from".to_string(),
            ));
        };
        if messages
            .iter()
            .all(|message| message.role == pi_protocol::Role::System)
        {
            return Err(AgentError::InvalidState(
                "No messages to continue from".to_string(),
            ));
        }
        if last.role != pi_protocol::Role::Assistant {
            let start = RunStart {
                continuation: true,
                skip_initial_steering_poll: false,
            };
            return self.run_messages(Vec::new(), start).await;
        }

        let steering = self.inner.queues().drain_steering();
        if !steering.is_empty() {
            self.emit_queue_snapshot();
            let start = RunStart {
                continuation: false,
                skip_initial_steering_poll: true,
            };
            return self.run_messages(steering, start).await;
        }
        let follow_up = self.inner.queues().drain_follow_up();
        if !follow_up.is_empty() {
            self.emit_queue_snapshot();
            return self.run_messages(follow_up, RunStart::default()).await;
        }
        Err(AgentError::InvalidState(
            "Cannot continue from message role: assistant".to_string(),
        ))
    }

    /// Announce the current queue contents to every subscriber.
    fn emit_queue_snapshot(&self) {
        let (steering, follow_up) = self.inner.queues().snapshot();
        self.emit(queue_update_event(&steering, &follow_up));
    }

    /// Enqueue a user message, drain the queue, and run a turn.
    ///
    /// The loop drives each turn through the streaming layer, executes
    /// any tool calls the model emits, and emits the full event union
    /// on every subscriber channel **at the moment each event happens** —
    /// provider deltas, per-tool `ToolExecutionStart` / `ToolExecutionEnd`
    /// and the turn boundaries. The call returns when the loop exits
    /// (either because the model stopped, the user hook requested an early
    /// exit, or the provider failed).
    ///
    /// A provider failure is handled like upstream inside the run — the
    /// turn closes with an error assistant message (`MessageEnd` /
    /// `TurnEnd` with [`StopReason::Error`](pi_protocol::StopReason::Error)),
    /// `AgentEnd` follows and [`AgentState::error_message`] is set — and is
    /// then *also* returned as `Err` here, so a caller that reports failures
    /// by return value (exit codes, error banners) keeps working.
    pub async fn prompt(&mut self, text: &str) -> Result<(), crate::agent_loop::AgentError> {
        self.prompt_content(vec![Content::text(text)]).await
    }

    /// Enqueue a user message built from pre-formed content blocks and run a
    /// turn. [`Agent::prompt`] is the text-only shorthand; the composer uses
    /// this to send a prompt that carries pasted image blocks alongside its
    /// text (upstream `UserMessage.content`, `packages/ai/src/types.ts`).
    ///
    /// The block list is used verbatim, so callers own the block order —
    /// text first, then one `Content::Image` per attachment, mirroring how a
    /// provider request is assembled.
    pub async fn prompt_content(
        &mut self,
        content: Vec<Content>,
    ) -> Result<(), crate::agent_loop::AgentError> {
        // `pi_perf`: the entry edge of a turn. A session where a submitted
        // prompt never produces `turn prompt_content` has lost the task or
        // the agent lock, not the provider — this edge is what tells the
        // two apart from a slow provider call downstream.
        tracing::info!(target: "pi_perf", "turn prompt_content entered");
        let user_message = Message {
            role: pi_protocol::Role::User,
            content,
            model: None,
        };
        // The loop emits the prompt's `UserMessage` right after `AgentStart` /
        // `TurnStart` (upstream order), so nothing is emitted here.
        self.queue.push(user_message);
        self.run_drained().await
    }

    /// Enqueue several user messages and run a **single** assistant turn
    /// over all of them.
    ///
    /// This is the delivery shape upstream's `all` queue mode produces
    /// (`PendingMessageQueue.drain()` returns every queued message, and
    /// `agent-loop.ts:199` pushes them into the context before streaming one
    /// response), and the difference from calling [`Agent::prompt`] in a loop
    /// is observable: the model sees all N user messages in one turn and
    /// answers them together, instead of answering them N times.
    ///
    /// `one-at-a-time` is the upstream default (`agent.ts:231`), so this is
    /// the rarer shape and stays opt-in.
    pub async fn prompt_messages(
        &mut self,
        texts: &[String],
    ) -> Result<(), crate::agent_loop::AgentError> {
        for text in texts {
            let user_message = Message {
                role: pi_protocol::Role::User,
                content: vec![Content::text(text.clone())],
                model: None,
            };
            self.queue.push(user_message);
        }
        self.run_drained().await
    }

    /// Drain the queue and drive one agent run over everything in it.
    ///
    /// Shared by [`Agent::prompt_content`] and [`Agent::prompt_messages`]:
    /// both differ only in how many messages they enqueue first, and both
    /// then hand the same drained batch to [`AgentLoop::run`].
    async fn run_drained(&mut self) -> Result<(), crate::agent_loop::AgentError> {
        let drained = self.queue.drain();
        if drained.is_empty() {
            return Ok(());
        }
        self.run_messages(drained, RunStart::default()).await
    }

    /// Drive one agent run over `drained` (empty for a continuation),
    /// bracketed by the facade events and hooks.
    async fn run_messages(
        &mut self,
        drained: Vec<Message>,
        start: RunStart,
    ) -> Result<(), crate::agent_loop::AgentError> {
        // Install a fan-out observer for the duration of the run. The loop
        // calls it synchronously at every real event point, so subscribers
        // observe deltas and tool execution while the turn is still running.
        // The closure captures an `Arc` clone of the subscriber list (not the
        // `Agent`), so the loop can be driven from outside this borrow.
        let subscribers = self.subscribers.clone();
        let observer: EventObserver = Arc::new(move |event: AgentEvent| {
            emit_to(&subscribers, event);
        });
        self.inner.set_event_observer(Some(observer.clone()));
        // Upstream `before_agent_start`: after the prompt was expanded, before
        // the agent loop. A handler may replace the system prompt for this run
        // and inject custom messages after the prompt; the next run resets to
        // the base prompt unless a handler overrides it again
        // (`agent-session.ts:1285`).
        let mut drained = drained;
        let prompt_text: String = drained
            .iter()
            .map(content_text)
            .collect::<Vec<_>>()
            .join("\n");
        // A pure continuation carries no prompt, so there is nothing for
        // `before_agent_start` to see; the run keeps the current prompt.
        if !start.continuation {
            let hook_start = std::time::Instant::now();
            let base_prompt = self.base_system_prompt.clone();
            let has_lifecycle = self.inner.hooks().has_lifecycle();
            let output = if has_lifecycle {
                let input = BeforeAgentStartInput {
                    prompt: prompt_text,
                    images: drained
                        .iter()
                        .flat_map(|message| message.content.iter())
                        .filter_map(|block| match block {
                            Content::Image(image) => Some(image.clone()),
                            _ => None,
                        })
                        .collect(),
                    system_prompt: base_prompt.clone(),
                    tool_names: self
                        .inner
                        .state()
                        .tool_definitions(self.inner.config())
                        .into_iter()
                        .map(|definition| definition.name)
                        .collect(),
                };
                self.inner
                    .hooks()
                    .invoke_before_agent_start_run(&input)
                    .await
            } else {
                BeforeAgentStartOutput::default()
            };
            tracing::info!(
                target: "pi_perf",
                has_lifecycle,
                hook_ms = format_args!("{:.1}", hook_start.elapsed().as_secs_f64() * 1000.0),
                "turn before_agent_start"
            );
            self.inner.state_mut().system_prompt = output.system_prompt.unwrap_or(base_prompt);
            // Handler messages ride right after the prompt (upstream puts
            // them after the starting message and pending nextTurn ones).
            drained.extend(output.messages);
        }
        // Each round is one `agent_start`..`agent_end` bracket, like upstream's
        // `agent.prompt()` / `agent.continue()` pair. A round after the first
        // only happens when an `agent_before_settle` handler asked for one.
        let mut round_messages = drained;
        let mut round_start = start;
        let mut rounds = 0usize;
        let (result, provider_error, aborted) = loop {
            self.inner.set_event_observer(Some(observer.clone()));
            // Bracket the run for extensions (upstream `agent_start`).
            self.emit(AgentEvent::AgentStart);
            let run_start = std::time::Instant::now();
            let result = self
                .inner
                .run_with(round_messages, round_start, |_turn: &TurnOutcome| {})
                .await;
            let provider_error = self.inner.take_last_error();
            tracing::info!(
                target: "pi_perf",
                run_ms = format_args!("{:.1}", run_start.elapsed().as_secs_f64() * 1000.0),
                ok = result.is_ok(),
                "turn run done"
            );
            // Clear the observer on every path — including the error path — so
            // a later `run` on the same loop starts without a stale sink.
            self.inner.set_event_observer(None);
            // `agent_end` brackets the run; emit it before propagating an
            // error so subscribers always observe the run close.
            self.emit(AgentEvent::AgentEnd {
                messages: self.inner.state().messages.clone(),
            });
            let last_stop = result
                .as_ref()
                .ok()
                .map(|outcome| outcome.message.stop_reason);
            let aborted = last_stop == Some(pi_protocol::StopReason::Aborted)
                || self.inner.cancellation_token().is_cancelled();
            let errored = result.is_err()
                || provider_error.is_some()
                || last_stop == Some(pi_protocol::StopReason::Error);
            // Upstream `agent_before_settle`: the last chance to append
            // entries or ensure one more request before the run settles.
            if result.is_ok() && self.inner.hooks().has_lifecycle() {
                let outcome_kind = if aborted {
                    pi_protocol::AgentActivityOutcome::Aborted
                } else if errored {
                    pi_protocol::AgentActivityOutcome::Error
                } else {
                    pi_protocol::AgentActivityOutcome::Completed
                };
                let boundary = self
                    .inner
                    .hooks()
                    .invoke_agent_before_settle(outcome_kind, &self.inner.state().messages)
                    .await;
                let injected = boundary_entries_to_messages(&boundary.entries);
                if boundary.continue_run && !aborted && rounds < MAX_SETTLE_CONTINUATIONS {
                    let tail_is_assistant = self
                        .inner
                        .state()
                        .messages
                        .last()
                        .map(|message| message.role == pi_protocol::Role::Assistant)
                        .unwrap_or(true);
                    if !injected.is_empty() {
                        rounds += 1;
                        round_messages = injected;
                        round_start = RunStart::default();
                        continue;
                    }
                    if !tail_is_assistant {
                        rounds += 1;
                        round_messages = Vec::new();
                        round_start = RunStart {
                            continuation: true,
                            skip_initial_steering_poll: false,
                        };
                        continue;
                    }
                    tracing::warn!(
                        target: "pi_extension",
                        "agent_before_settle asked to continue but the context ends on an assistant message"
                    );
                } else if !injected.is_empty() {
                    self.inner.state_mut().messages.extend(injected);
                }
            }
            break (result, provider_error, aborted);
        };
        // Upstream `agent_settled`: the run is over and nothing (retry,
        // auto-compaction, queued continuation) will restart the loop on its
        // own. Emitted on the error path too, so a plugin's `finally`-style
        // cleanup always runs.
        self.inner.hooks().invoke_agent_settled_with(aborted).await;
        // …and the same edge as an event, so a headless consumer watching
        // `Agent::subscribe` sees the run close. The hook call above only
        // reaches plugins; nothing downstream of the agent (the TUI footer,
        // `--mode json`, `--rpc`) was told.
        self.emit(AgentEvent::AgentSettled);
        result?;
        // The run already closed the failed turn on the event feed; the
        // error is returned as well so callers that report failures by
        // return value keep doing so.
        match provider_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Emit an event to every subscriber. Subscribers whose channel is
    /// closed are silently skipped. Public so the TUI / extension
    /// bridge can re-emit events they want to surface (e.g. when the
    /// `Agent::prompt` call returns an error and the TUI wants to
    /// surface it).
    pub fn emit(&self, event: AgentEvent) {
        let mut guard = self.subscribers.lock();
        guard.retain(|tx| tx.send(event.clone()).is_ok());
    }

    /// An owned handle that does what [`Agent::emit`] does, for code that
    /// must emit from a closure that outlives the `&Agent` borrow (e.g. a
    /// summarization retry callback).
    pub fn event_sink(&self) -> Arc<dyn Fn(AgentEvent) + Send + Sync> {
        let subscribers = self.subscribers.clone();
        Arc::new(move |event| emit_to(&subscribers, event))
    }
}

/// Send one event to every subscriber. Subscribers whose channel is closed
/// are pruned.
fn emit_to(subscribers: &Arc<Mutex<Vec<SubscriberSender>>>, event: AgentEvent) {
    let mut guard = subscribers.lock();
    guard.retain(|tx| tx.send(event.clone()).is_ok());
}

/// Upper bound on `agent_before_settle` continuations per prompt, so a
/// handler that always answers `continue` cannot loop forever.
const MAX_SETTLE_CONTINUATIONS: usize = 32;

/// Flatten a message's text blocks. Used for `before_agent_start.prompt`,
/// which upstream carries as a plain string.
fn content_text(message: &Message) -> String {
    let mut out = String::new();
    for block in &message.content {
        if let pi_protocol::Content::Text(text) = block {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&text.text);
        }
    }
    out
}
