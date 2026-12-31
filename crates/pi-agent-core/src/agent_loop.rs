//! Agent loop — the Rust port of `packages/agent/src/agent-loop.ts`.
//!
//! One [`AgentLoop::run`] drives turns until the agent would stop:
//!
//! * a turn streams one assistant response and runs the tool batch it
//!   produced ([`crate::tool_batch`]);
//! * **steering** messages ([`AgentQueues::steer`]) are polled before the
//!   first turn and after every `turn_end`, and injected at the start of the
//!   next turn — even while tool calls keep the run going;
//! * **follow-up** messages ([`AgentQueues::follow_up`]) are polled only when
//!   the agent would otherwise stop, and start another turn;
//! * a provider failure does not escape as an error mid-turn: it becomes an
//!   assistant message with [`StopReason::Error`] and an `error_message`,
//!   closed with `MessageEnd` / `TurnEnd`, and the run ends normally
//!   (upstream `stopReason: "error"`). The original [`AgentError`] is kept
//!   for the caller in [`AgentLoop::take_last_error`]. An aborted response
//!   ends the run the same way;
//! * a response cut off at the output token limit
//!   ([`StopReason::MaxTokens`], upstream `"length"`) fails every tool call
//!   it carries instead of executing possibly truncated arguments.
//!
//! # Cancellation
//!
//! The loop's [`CancellationToken`] is raced against the provider stream and
//! honoured by the tool batch the way upstream honours its `AbortSignal`; a
//! cancelled run never chains into another turn.

use futures::StreamExt;
use parking_lot::Mutex;
use pi_ai::stream::SharedStreamFn;
use pi_protocol::{
    AssistantMessage, AssistantMessageEvent, Content, Context as AgentContext, Message, Role,
    StopReason, ToolExecutionMode, ToolResult,
};
use pi_telemetry::{IntoTelemetryError, SpanError, SpanOptions, SpanRef, TelemetryContextExt};
use std::sync::Arc;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::events::{AgentEvent, AssistantMessageUpdate};
use crate::hooks::{
    boundary_entries_to_messages, AgentHookAdapter, AgentLoopTurnUpdate, FinishTurnDecision,
    PrepareNextTurnContext, PrepareRequestContext, ShouldStopAfterTurnContext, ThinkingLevel,
    TurnEndInfo,
};
use crate::queue::AgentQueues;
use crate::retry::{retry_assistant_call, RetryCallbacks, RetryControl, RetryPolicy};
use crate::state::{AgentConfig, AgentRunStatus, AgentState};
use crate::telemetry::{attribute_name, request_error_attributes, response_attributes, span_name};
use crate::tool_batch::{
    execute_tool_calls, fail_truncated_tool_calls, tool_result_message, ToolBatchContext,
};
use crate::tools::ToolExecutor;

/// A provider phase (request open, time-to-first-event) over this budget is
/// worth a `pi_perf` warning on its own. Half a second is far below anything
/// a provider can blame on itself and far above what a loopback or warm TLS
/// connection costs, so crossing it means something in this process is
/// holding the turn — a hook, a lock, or the request build.
const SLOW_PROVIDER_PHASE_MS: f64 = 500.0;

/// Ceiling on the *open* phase of a provider call: from handing the request to
/// the adapter until it yields a stream.
///
/// This phase is the one the cancel signal could not reach. Every later read is
/// raced against it (see the stream loop), and the backoff sleep is raced in
/// `retry.rs`, but `stream_simple` used to be awaited bare — so a provider that
/// completed the connection and then never sent the response head left the turn
/// running with no bound and no way for the user to escape it. The deadline is
/// generous because the phase legitimately includes TLS setup and the upload of
/// a large prompt; crossing it means the provider is not answering at all, which
/// surfaces as a retryable stream error instead of a hang.
///
/// Nothing bounds the *stream* itself: once bytes are arriving, a long
/// generation is a healthy response.
const PROVIDER_OPEN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Errors the agent loop can surface to its caller.
#[derive(Debug, Clone, Error)]
pub enum AgentError {
    /// Streaming layer returned an error.
    #[error("stream error: {0}")]
    Stream(String),
    /// Tool execution failed.
    #[error("tool error in {tool}: {message}")]
    Tool {
        /// Tool name.
        tool: String,
        /// Error message.
        message: String,
    },
    /// Provider produced an `AssistantMessageEvent::Error`.
    #[error("provider error: {0}")]
    Provider(String),
    /// The call is not valid in the agent's current state (upstream's
    /// `continue()` preconditions, e.g. "Cannot continue from message role:
    /// assistant").
    #[error("{0}")]
    InvalidState(String),
}

impl AgentError {
    /// The bare error text, without the variant prefix `Display` adds — what
    /// upstream stores in `AssistantMessage.errorMessage`.
    pub fn message_text(&self) -> String {
        match self {
            AgentError::Stream(message)
            | AgentError::Provider(message)
            | AgentError::InvalidState(message) => message.clone(),
            AgentError::Tool { .. } => self.to_string(),
        }
    }
}

/// Outcome of a single [`AgentLoop::run`] invocation.
#[derive(Debug, Clone)]
pub struct TurnOutcome {
    /// Final assistant message.
    pub message: AssistantMessage,
    /// Tool results produced by this invocation (one per tool call).
    pub tool_results: Vec<Message>,
    /// True if the loop asked the model to call a tool and that tool ran.
    pub tool_executed: bool,
}

/// Snapshot of the live loop configuration — `model` plus the optional
/// `thinking_level` override a `prepare_next_turn` hook can install.
#[derive(Debug, Clone)]
pub struct LoopConfig {
    /// Active model. Mutated in place by `prepare_next_turn`.
    pub model: pi_protocol::Model,
    /// Optional thinking level override.
    pub thinking_level: Option<crate::hooks::ThinkingLevel>,
    /// How a tool batch without any `Sequential` tool is dispatched.
    /// Copied from [`AgentConfig::tool_execution`].
    pub tool_execution: ToolExecutionMode,
    /// Agent-level retry budget for the assistant call. Copied from
    /// [`AgentConfig::retry`] — `prepare_next_turn` cannot change it.
    pub retry: RetryPolicy,
    /// Handle for cancelling a retry without ending the turn. Copied from
    /// [`AgentConfig::retry_control`].
    pub retry_control: Option<Arc<RetryControl>>,
}

impl From<&AgentConfig> for LoopConfig {
    fn from(config: &AgentConfig) -> Self {
        Self {
            model: config.model.clone(),
            thinking_level: None,
            tool_execution: config.tool_execution,
            retry: config.retry,
            retry_control: config.retry_control.clone(),
        }
    }
}

/// One assistant response plus the tool batch it triggered.
struct TurnBatch {
    message: AssistantMessage,
    tool_results: Vec<ToolResult>,
    /// Every finalized tool call asked the loop to stop after the batch.
    terminate: bool,
    /// The provider failure the message was synthesized from, if any.
    error: Option<AgentError>,
}

/// A value produced by a span whose work failed: carries the error for the
/// span status and the value the caller still needs.
struct Failed<T> {
    error: AgentError,
    value: T,
}

impl<T> IntoTelemetryError for Failed<T> {
    fn telemetry_error(&self) -> SpanError {
        self.error.telemetry_error()
    }
}

/// How a run starts.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RunStart {
    /// Run one turn from the current context even without new prompts
    /// (upstream `agentLoopContinue`).
    pub continuation: bool,
    /// Skip the steering poll before the first turn — set when the prompts
    /// *are* the steering messages just drained, so one-at-a-time mode does
    /// not deliver two in the same turn.
    pub skip_initial_steering_poll: bool,
}

/// Sink the loop calls **synchronously at every real event point** — the
/// moment a turn starts, a provider delta arrives, a tool call is dispatched
/// or finishes.
///
/// The observer is a plain `Fn` (no `async`): events are emitted in the order
/// the loop produces them, and a fan-out that pushes onto channels cannot
/// reorder them. `Agent` installs one that fans every event out to its
/// [`subscribe`](crate::Agent::subscribe) channels; the TUI, the RPC pump and
/// the WASM bridge all consume that single feed.
///
/// A loop without an observer behaves exactly as before — the events are
/// simply dropped, not buffered.
pub type EventObserver = Arc<dyn Fn(AgentEvent) + Send + Sync>;

/// The text a queued [`Message`] contributes to the queue listing.
///
/// Upstream's `queue_update` carries `readonly string[]`, so the wire value
/// is a prompt, not a message object. Non-text blocks (images, tool
/// results) are skipped: they cannot be rendered as a queued prompt, and
/// substituting a placeholder would make the queue disagree with what the
/// loop actually sends.
pub(crate) fn message_text(message: &Message) -> String {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            pi_protocol::Content::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `QueueUpdate` event for a queue snapshot.
pub(crate) fn queue_update_event(steering: &[Message], follow_up: &[Message]) -> AgentEvent {
    AgentEvent::QueueUpdate {
        steering: steering.iter().map(message_text).collect(),
        follow_up: follow_up.iter().map(message_text).collect(),
    }
}

/// Forward one event to an optional observer.
fn emit_event(observer: Option<&EventObserver>, event: AgentEvent) {
    if let Some(observer) = observer {
        observer(event);
    }
}

/// Single agent turn entry point.
#[derive(Clone)]
pub struct AgentLoop {
    config: AgentConfig,
    state: AgentState,
    hooks: AgentHookAdapter,
    queues: AgentQueues,
    signal: CancellationToken,
    observer: Option<EventObserver>,
    /// Session thinking level applied to the next provider call.
    ///
    /// Carried on the loop (not on [`AgentConfig`]) so the value survives the
    /// per-run `LoopConfig` rebuild and is overridable per turn by a
    /// `prepare_next_turn` hook. `None` until the session sets one; the
    /// provider call then keeps its previous default.
    thinking_level: Option<crate::hooks::ThinkingLevel>,
    /// Live runtime view, reduced from the event feed during a run.
    status: Arc<Mutex<AgentRunStatus>>,
    /// The provider failure the last run ended with, if any.
    last_error: Option<AgentError>,
}

impl AgentLoop {
    /// Construct a loop from a configuration, initial state, and hook
    /// adapter.
    pub fn new(config: AgentConfig, state: AgentState, hooks: AgentHookAdapter) -> Self {
        Self {
            config,
            state,
            hooks,
            queues: AgentQueues::default(),
            signal: CancellationToken::new(),
            observer: None,
            thinking_level: None,
            status: Arc::new(Mutex::new(AgentRunStatus::default())),
            last_error: None,
        }
    }

    /// Install (or clear) the [`EventObserver`] the loop reports to.
    ///
    /// [`Agent::prompt`](crate::Agent::prompt) sets a fan-out observer for the
    /// duration of the call and clears it afterwards; standalone
    /// [`AgentLoop::run`] callers may install their own.
    pub fn set_event_observer(&mut self, observer: Option<EventObserver>) {
        self.observer = observer;
    }

    /// Borrow the currently-installed observer, if any.
    pub fn event_observer(&self) -> Option<&EventObserver> {
        self.observer.as_ref()
    }

    /// Borrow the current state.
    pub fn state(&self) -> &AgentState {
        &self.state
    }

    /// Mutable borrow of the state — used by [`Agent`] for
    /// per-turn overrides and by the session layer to inspect /
    /// mutate the message log.
    pub fn state_mut(&mut self) -> &mut AgentState {
        &mut self.state
    }

    /// Borrow the configuration.
    pub fn config(&self) -> &AgentConfig {
        &self.config
    }

    /// Mutable borrow of the configuration — used by [`Agent::set_model`]
    /// to swap the active model between turns.
    pub fn config_mut(&mut self) -> &mut AgentConfig {
        &mut self.config
    }

    /// The session thinking level applied to the next provider call.
    ///
    /// `None` means no level has been chosen; a `prepare_next_turn` hook can
    /// still install one for a single turn via
    /// [`AgentLoopTurnUpdate::thinking_level`](crate::hooks::AgentLoopTurnUpdate::thinking_level).
    pub fn thinking_level(&self) -> Option<crate::hooks::ThinkingLevel> {
        self.thinking_level
    }

    /// Set the session thinking level for every following turn. The value is
    /// copied into each run's [`LoopConfig`] before the provider call is
    /// assembled.
    ///
    /// Emits [`AgentEvent::ThinkingLevelChanged`] when the value actually
    /// changes. Re-setting the same level is silent, because the event's
    /// meaning upstream is "the user picked a different level" — a client
    /// that re-renders its indicator on every event would flicker when a
    /// settings file round-tripped the same value.
    pub fn set_thinking_level(&mut self, level: crate::hooks::ThinkingLevel) {
        if self.thinking_level == Some(level) {
            return;
        }
        self.thinking_level = Some(level);
        emit_event(
            self.observer.as_ref(),
            AgentEvent::ThinkingLevelChanged { level },
        );
    }

    /// Borrow the hook adapter driving this loop.
    pub fn hooks(&self) -> &AgentHookAdapter {
        &self.hooks
    }

    /// Mutable borrow of the hook adapter — tests use this to swap hooks
    /// in mid-run.
    pub fn hooks_mut(&mut self) -> &mut AgentHookAdapter {
        &mut self.hooks
    }

    /// Cooperative cancellation handle handed to tool executors.
    pub fn cancellation_token(&self) -> CancellationToken {
        self.signal.clone()
    }

    /// Borrow the retry-cancellation handle, if one was configured.
    pub fn retry_control(&self) -> Option<&Arc<RetryControl>> {
        self.config.retry_control.as_ref()
    }

    /// Replace the retry budget. Applies from the next turn: `LoopConfig` is
    /// rebuilt from this configuration each run, so a `set_auto_retry` does
    /// not have to restart the loop to take effect.
    pub fn set_retry_policy(&mut self, retry: RetryPolicy) {
        self.config.retry = retry;
    }

    /// Replace the cancellation handle for the run. Cancelling the installed
    /// token stops the in-flight provider stream (the response body is dropped,
    /// closing the connection) and the active tool batch; the running turn then
    /// closes with `StopReason::Aborted` and the loop does not chain into
    /// another turn.
    pub fn set_cancellation_token(&mut self, signal: CancellationToken) {
        self.signal = signal;
    }

    /// The steering / follow-up queues this loop polls. Cloning the handle
    /// shares the queues, so a host can steer into a live run from another
    /// task.
    pub fn queues(&self) -> &AgentQueues {
        &self.queues
    }

    /// Shared live view of the run status (upstream `AgentState`'s
    /// `isStreaming` / `streamingMessage` / `pendingToolCalls` /
    /// `errorMessage`). Readable while a run holds the loop.
    pub fn run_status(&self) -> Arc<Mutex<AgentRunStatus>> {
        self.status.clone()
    }

    /// Take the provider failure the last run ended with.
    ///
    /// A failed provider call no longer makes [`AgentLoop::run`] return
    /// `Err`: the run closes the turn with an error assistant message and
    /// returns normally, as upstream does. The original error is parked here
    /// for callers that still need to report it (an exit code, an error
    /// banner).
    pub fn take_last_error(&mut self) -> Option<AgentError> {
        self.last_error.take()
    }

    /// Add a user message to the log. Real draining happens during
    /// [`AgentLoop::run`].
    pub fn push_user(&mut self, message: Message) {
        self.state.messages.push(message);
    }

    /// Queue a follow-up message: it runs once the agent would otherwise
    /// stop (upstream `Agent.followUp`).
    ///
    /// Emits [`AgentEvent::QueueUpdate`] with both queues on the loop's
    /// observer, matching upstream's `_emitQueueUpdate`
    /// (`agent-session.ts:592`), so a client can render "queued" without
    /// polling.
    pub fn push_follow_up(&mut self, message: Message) {
        self.queues.follow_up_silent(message);
        self.emit_queue_update(self.observer.as_ref());
    }

    /// Queue a steering message: it is injected at the next turn boundary,
    /// even while tool calls keep the run going (upstream `Agent.steer`).
    /// Emits [`AgentEvent::QueueUpdate`] like [`Self::push_follow_up`].
    pub fn push_steering(&mut self, message: Message) {
        self.queues.steer_silent(message);
        self.emit_queue_update(self.observer.as_ref());
    }

    /// Emit the current state of both queues.
    fn emit_queue_update(&self, observer: Option<&EventObserver>) {
        let (steering, follow_up) = self.queues.snapshot();
        emit_event(observer, queue_update_event(&steering, &follow_up));
    }

    /// Number of queued follow-up messages waiting to be processed.
    pub fn follow_up_len(&self) -> usize {
        self.queues.follow_up_len()
    }

    /// Number of queued steering messages waiting to be injected.
    pub fn steering_len(&self) -> usize {
        self.queues.steering_len()
    }

    /// Drain steering messages for the next turn, announcing the drain.
    fn poll_steering(&self, observer: &EventObserver) -> Vec<Message> {
        let drained = self.queues.drain_steering();
        if !drained.is_empty() {
            self.emit_queue_update(Some(observer));
        }
        drained
    }

    /// Drain follow-up messages once the agent would stop, announcing the
    /// drain.
    fn poll_follow_up(&self, observer: &EventObserver) -> Vec<Message> {
        let drained = self.queues.drain_follow_up();
        if !drained.is_empty() {
            self.emit_queue_update(Some(observer));
        }
        drained
    }

    /// Run the loop until the agent would stop, calling
    /// `should_stop_after_turn` and `prepare_next_turn` at the right
    /// points and forwarding their decisions to the live configuration.
    ///
    /// Returns the outcome of the *final* turn. A provider failure ends the
    /// run with an error assistant message (see the module docs) and still
    /// returns `Ok`; [`Self::take_last_error`] yields the failure.
    ///
    /// When [`AgentConfig::telemetry`] is set, the whole invocation runs
    /// inside a `pi.harness.run` span so every turn / request / tool span
    /// nests underneath it.
    pub async fn run(
        &mut self,
        prompts: Vec<Message>,
        on_turn: impl FnMut(&TurnOutcome) + Send,
    ) -> Result<TurnOutcome, AgentError> {
        self.run_with(prompts, RunStart::default(), on_turn).await
    }

    /// Continue from the current context without adding a message
    /// (upstream `agentLoopContinue`) — e.g. to retry after a failed turn.
    ///
    /// The last message must not be an assistant message; providers reject
    /// a request that ends on one.
    pub async fn run_continue(
        &mut self,
        on_turn: impl FnMut(&TurnOutcome) + Send,
    ) -> Result<TurnOutcome, AgentError> {
        match self.state.messages.last() {
            None => Err(AgentError::InvalidState(
                "Cannot continue: no messages in context".to_string(),
            )),
            Some(message) if message.role == Role::Assistant => Err(AgentError::InvalidState(
                "Cannot continue from message role: assistant".to_string(),
            )),
            Some(_) => {
                let start = RunStart {
                    continuation: true,
                    skip_initial_steering_poll: false,
                };
                self.run_with(Vec::new(), start, on_turn).await
            }
        }
    }

    /// Shared entry for [`Self::run`] / [`Self::run_continue`]: wraps the run
    /// in its telemetry span.
    pub(crate) async fn run_with(
        &mut self,
        prompts: Vec<Message>,
        start: RunStart,
        on_turn: impl FnMut(&TurnOutcome) + Send,
    ) -> Result<TurnOutcome, AgentError> {
        let root = self.config.telemetry.clone();
        match root {
            None => self.run_inner(prompts, start, on_turn, None).await,
            Some(root) => {
                let options = SpanOptions::new(span_name::HARNESS_RUN)
                    .with_attribute(attribute_name::OPERATION_KIND, "run");
                let result = root
                    .start_span_with(options, |span| async move {
                        let outcome = self
                            .run_inner(prompts, start, on_turn, Some(span.clone()))
                            .await;
                        let failure = match &outcome {
                            Err(error) => Some(error.clone()),
                            Ok(_) => self.last_error.clone(),
                        };
                        let mut attributes = pi_telemetry::SpanAttributes::new();
                        attributes.insert(
                            attribute_name::OPERATION_OUTCOME.to_owned(),
                            if failure.is_none() {
                                "completed"
                            } else {
                                "failed"
                            }
                            .into(),
                        );
                        span.set_attributes(attributes);
                        match failure {
                            None => Ok(outcome),
                            Some(error) => Err(Failed {
                                error,
                                value: outcome,
                            }),
                        }
                    })
                    .await;
                match result {
                    Ok(outcome) => outcome,
                    Err(failed) => failed.value,
                }
            }
        }
    }

    /// Bracket a run with the runtime status: streaming on entry, idle (and
    /// copied onto the state) on exit.
    async fn run_inner(
        &mut self,
        prompts: Vec<Message>,
        start: RunStart,
        mut on_turn: impl FnMut(&TurnOutcome) + Send,
        root: Option<SpanRef>,
    ) -> Result<TurnOutcome, AgentError> {
        self.last_error = None;
        let started = {
            let mut status = self.status.lock();
            *status = AgentRunStatus {
                is_streaming: true,
                ..AgentRunStatus::default()
            };
            status.clone()
        };
        self.state.apply_run_status(&started);
        // The observer is read once per run so a caller that clears it
        // mid-run (or installs one from another task) cannot interleave two
        // feeds. Every event also folds into the live status.
        let status = self.status.clone();
        let downstream = self.observer.clone();
        let observer: EventObserver = Arc::new(move |event: AgentEvent| {
            status.lock().reduce(&event);
            if let Some(downstream) = downstream.as_ref() {
                downstream(event);
            }
        });

        let outcome = self
            .drive(prompts, start, &mut on_turn, root, &observer)
            .await;

        let finished = {
            let mut status = self.status.lock();
            status.is_streaming = false;
            status.streaming_message = None;
            status.pending_tool_calls.clear();
            status.clone()
        };
        self.state.apply_run_status(&finished);
        outcome
    }

    /// The loop body (upstream `runLoop`).
    async fn drive(
        &mut self,
        prompts: Vec<Message>,
        start: RunStart,
        on_turn: &mut (impl FnMut(&TurnOutcome) + Send),
        root: Option<SpanRef>,
        observer: &EventObserver,
    ) -> Result<TurnOutcome, AgentError> {
        let mut new_messages: Vec<Message> = prompts.clone();
        for prompt in &prompts {
            self.state.messages.push(prompt.clone());
        }

        let mut current_context: AgentContext = AgentContext {
            system_prompt: self.state.system_prompt.clone(),
            messages: self.state.messages.clone(),
            tools: self.state.tool_definitions(&self.config),
        };
        let mut loop_config: LoopConfig = (&self.config).into();
        // The session-level thinking level seeds every run of the loop; a
        // `prepare_next_turn` hook may still override it per turn through
        // `apply_turn_update`.
        loop_config.thinking_level = self.thinking_level;

        let mut last_completed_turn: Option<ShouldStopAfterTurnContext> = None;
        let mut last_outcome: Option<TurnOutcome> = None;
        let mut turn_id: u64 = 0;
        // Set once a `prepare_next_turn` hook supplied its own tool list;
        // otherwise the advertised tools are refreshed from the executor and
        // the allowlist before every turn.
        let mut tools_from_hook = false;
        // Steering typed while the run was being set up is delivered with
        // the first turn (upstream polls `getSteeringMessages` up front).
        let mut pending_messages: Vec<Message> = if start.skip_initial_steering_poll {
            Vec::new()
        } else {
            self.poll_steering(observer)
        };
        let mut has_more_tool_calls = !prompts.is_empty() || start.continuation;
        // Upstream `explicitContinuation`: a `finish_turn` hook asked for one
        // more request even though nothing else continues the run.
        let mut explicit_continuation = false;

        'run: loop {
            while has_more_tool_calls || !pending_messages.is_empty() {
                turn_id += 1;
                // Step 1 — `prepare_next_turn` before every turn but the
                // first. Preparation can be long-running (compaction), so
                // steering queued meanwhile is picked up — but only when the
                // earlier poll returned nothing, or one-at-a-time mode would
                // deliver two messages in this turn.
                if let Some(turn) = last_completed_turn.take() {
                    let prepare_ctx = PrepareNextTurnContext::from(turn);
                    if let Some(update) = self.hooks.invoke_prepare_next_turn(prepare_ctx).await {
                        if let Some(context) = update.context.as_ref() {
                            tools_from_hook = !context.tools.is_empty();
                        }
                        apply_turn_update(&update, &mut current_context, &mut loop_config);
                    }
                    if pending_messages.is_empty() {
                        pending_messages = self.poll_steering(observer);
                    }
                }

                emit_event(Some(observer), AgentEvent::TurnStart);

                // The prompt messages open the run right after `agent_start`
                // / `turn_start` (upstream `runAgentLoop`).
                if turn_id == 1 {
                    for prompt in &prompts {
                        emit_event(Some(observer), AgentEvent::UserMessage(prompt.clone()));
                    }
                }

                // Step 2 — inject queued steering / follow-up messages
                // before the next assistant response.
                for message in pending_messages.drain(..) {
                    current_context.messages.push(message.clone());
                    new_messages.push(message.clone());
                    emit_event(Some(observer), AgentEvent::UserMessage(message));
                }

                if !tools_from_hook {
                    current_context.tools = self.state.tool_definitions(&self.config);
                }
                // Upstream `prepareRequest`: may replace the context, model
                // and thinking level right before the request.
                if self.hooks.prepare_request.is_some() {
                    let request = PrepareRequestContext {
                        context: current_context.clone(),
                        model: loop_config.model.clone(),
                        thinking_level: loop_config.thinking_level.unwrap_or(ThinkingLevel::Off),
                    };
                    if let Some(update) = self.hooks.invoke_prepare_request(request).await {
                        if let Some(context) = update.context.as_ref() {
                            tools_from_hook = !context.tools.is_empty();
                        }
                        apply_turn_update(&update, &mut current_context, &mut loop_config);
                    }
                }

                // Upstream `context` (`transformContext`): fired before each
                // provider call so a plugin can rewrite the message list the
                // request carries. The result applies to **this request
                // only**; the persistent context (and therefore the session
                // log) keeps every message.
                let request_context = if self.hooks.has_lifecycle() {
                    let messages = self
                        .hooks
                        .invoke_context(current_context.messages.clone())
                        .await;
                    // Upstream `context_with_system` runs after `context` and
                    // sees the transcript with the system prompt first; its
                    // output is used as returned, so a rewritten leading
                    // system message becomes this request's prompt.
                    let (system_prompt, messages) = self
                        .hooks
                        .invoke_context_with_system(&current_context.system_prompt, messages)
                        .await;
                    Some(AgentContext {
                        system_prompt,
                        messages,
                        tools: current_context.tools.clone(),
                    })
                } else {
                    None
                };
                let turn_context: &AgentContext =
                    request_context.as_ref().unwrap_or(&current_context);

                // Step 3 — stream one assistant response and run the tool
                // batch it produced, inside a `pi.harness.turn` span when
                // telemetry is installed.
                let batch = match root.as_ref() {
                    None => {
                        run_turn_batch(
                            &self.config.stream_fn,
                            turn_context,
                            &loop_config,
                            self.config.tool_executor.as_ref(),
                            &self.hooks,
                            &self.signal,
                            TurnSinks {
                                observer: Some(observer),
                                telemetry: None,
                            },
                        )
                        .await
                    }
                    Some(parent) => {
                        let stream_fn = self.config.stream_fn.clone();
                        let executor = self.config.tool_executor.clone();
                        let hooks = self.hooks.clone();
                        let signal = self.signal.clone();
                        let context = turn_context.clone();
                        let loop_config = loop_config.clone();
                        let observer = observer.clone();
                        let options = SpanOptions::new(span_name::HARNESS_TURN)
                            .with_attribute(attribute_name::TURN_ID, turn_id.to_string());
                        let result = parent
                            .start_span_with(options, move |turn_span| async move {
                                let batch = run_turn_batch(
                                    &stream_fn,
                                    &context,
                                    &loop_config,
                                    executor.as_ref(),
                                    &hooks,
                                    &signal,
                                    TurnSinks {
                                        observer: Some(&observer),
                                        telemetry: Some(&turn_span),
                                    },
                                )
                                .await;
                                match batch.error.clone() {
                                    None => Ok(batch),
                                    Some(error) => Err(Failed {
                                        error,
                                        value: batch,
                                    }),
                                }
                            })
                            .await;
                        match result {
                            Ok(batch) => batch,
                            Err(failed) => failed.value,
                        }
                    }
                };
                let TurnBatch {
                    message: assistant_message,
                    tool_results,
                    terminate,
                    error,
                } = batch;
                if let Some(error) = error {
                    self.last_error = Some(error);
                }
                let ended = matches!(
                    assistant_message.stop_reason,
                    StopReason::Error | StopReason::Aborted
                );
                let assistant_log_message = Message {
                    role: Role::Assistant,
                    content: assistant_message.content.clone(),
                    model: Some(assistant_message.model.clone()),
                };
                // An errored response stays out of the provider-facing log.
                // Upstream keeps it in the transcript but `transformMessages`
                // drops every `stopReason: "error"` assistant message from
                // later requests; the Rust `Message` carries no stop reason to
                // drop it by, so it is never added. Subscribers still see it
                // (`MessageEnd` / `TurnEnd`) and the run returns it.
                if assistant_message.stop_reason != StopReason::Error {
                    current_context.messages.push(assistant_log_message.clone());
                }
                new_messages.push(assistant_log_message);

                // Step 4 — fold the tool results into the context.
                let mut tool_result_messages: Vec<Message> = Vec::with_capacity(tool_results.len());
                // The tool-result message events were already emitted by the
                // batch, as each call finished (upstream order).
                for result in &tool_results {
                    let msg = tool_result_message(result);
                    current_context.messages.push(msg.clone());
                    new_messages.push(msg.clone());
                    tool_result_messages.push(msg);
                }
                // Keep the persistent log in step with the run: a later
                // failure, abort or dropped future must not lose the turns
                // that already completed (upstream appends each message to
                // `state.messages` at `message_end`).
                self.state.messages = current_context.messages.clone();
                // Upstream: `hasMoreToolCalls = !batch.terminate` whenever the
                // message carried tool calls.
                has_more_tool_calls = !tool_result_messages.is_empty() && !terminate;

                // Upstream `turn_end` boundary (`emitBoundary`): handlers may
                // append `custom_message` entries to the context and ensure one
                // more request with `continue`. Other draft kinds need the
                // session store and stay with the host.
                let mut boundary_continue = false;
                if self.hooks.has_lifecycle() {
                    let boundary = self
                        .hooks
                        .invoke_turn_end(&TurnEndInfo {
                            turn_index: (turn_id - 1) as usize,
                            message: assistant_message.clone(),
                            tool_results: tool_result_messages.clone(),
                            context_messages: current_context.messages.clone(),
                        })
                        .await;
                    for message in boundary_entries_to_messages(&boundary.entries) {
                        current_context.messages.push(message.clone());
                        new_messages.push(message);
                    }
                    self.state.messages = current_context.messages.clone();
                    boundary_continue = boundary.continue_run;
                }

                let turn = ShouldStopAfterTurnContext {
                    message: assistant_message.clone(),
                    tool_results: tool_result_messages.clone(),
                    context: current_context.clone(),
                    new_messages: new_messages.clone(),
                };
                // Upstream `finishTurn`: before `turn_end`; for an errored or
                // aborted turn the hook still runs but its decision is
                // ignored.
                let decision = if self.hooks.finish_turn.is_some() {
                    self.hooks.invoke_finish_turn(turn.clone()).await
                } else {
                    None
                };
                let mut decision = decision.filter(|_| !ended);
                if boundary_continue && !ended && decision.is_none() {
                    decision = Some(FinishTurnDecision::Continue);
                }

                let outcome = TurnOutcome {
                    message: assistant_message,
                    tool_executed: !tool_result_messages.is_empty(),
                    tool_results: tool_result_messages,
                };
                emit_event(
                    Some(observer),
                    AgentEvent::TurnEnd {
                        message: outcome.message.clone(),
                        tool_results: outcome.tool_results.clone(),
                    },
                );
                on_turn(&outcome);
                last_outcome = Some(outcome);

                // Step 5 — an errored or aborted response ends the run
                // (upstream returns right after its `turn_end`); otherwise
                // the hooks may end it.
                let stop = self.hooks.invoke_should_stop(turn.clone()).await;
                if ended || stop || decision == Some(FinishTurnDecision::End) {
                    break 'run;
                }
                last_completed_turn = Some(turn);

                // A cancelled turn never chains into another one: the next
                // request would hit the provider with an already-fired
                // signal.
                if self.signal.is_cancelled() {
                    break 'run;
                }

                // Step 6 — steering queued during the turn goes into the
                // next one, whether or not tool calls continue the run.
                explicit_continuation = decision == Some(FinishTurnDecision::Continue);
                pending_messages = self.poll_steering(observer);
                if has_more_tool_calls || !pending_messages.is_empty() {
                    explicit_continuation = false;
                }
            }

            // Step 7 — the agent would stop here; follow-ups start another
            // turn.
            let follow_up = self.poll_follow_up(observer);
            if follow_up.is_empty() {
                // No natural request was selected: honour a `finish_turn`
                // `continue` with one more context-only turn.
                if explicit_continuation {
                    explicit_continuation = false;
                    has_more_tool_calls = true;
                    continue 'run;
                }
                break;
            }
            explicit_continuation = false;
            pending_messages = follow_up;
        }

        // Sync the log with the live context so subsequent `state.messages`
        // reads reflect the run.
        self.state.messages = current_context.messages;
        Ok(last_outcome.unwrap_or_else(|| TurnOutcome {
            message: AssistantMessage {
                model: loop_config.model.id.clone(),
                content: Vec::new(),
                stop_reason: StopReason::Empty,
                usage: pi_protocol::Usage::default(),
                error_message: None,
            },
            tool_results: Vec::new(),
            tool_executed: false,
        }))
    }
}

/// Apply an [`AgentLoopTurnUpdate`] to the live loop configuration. Each
/// `Some(_)` field overrides the previous value; `None` leaves the field
/// untouched.
fn apply_turn_update(
    update: &AgentLoopTurnUpdate,
    context: &mut AgentContext,
    config: &mut LoopConfig,
) {
    if let Some(replacement) = &update.context {
        *context = replacement.clone();
    }
    if let Some(model) = &update.model {
        config.model = model.clone();
    }
    if let Some(level) = update.thinking_level {
        config.thinking_level = Some(level);
    }
}

/// The two sinks a turn writes its observations to: the live event observer
/// (when a consumer is attached) and the telemetry span the turn runs inside
/// (when telemetry is enabled). Bundled so the turn plumbing keeps one
/// "where do the observations go" argument instead of one per sink.
#[derive(Clone, Copy)]
struct TurnSinks<'a> {
    observer: Option<&'a EventObserver>,
    telemetry: Option<&'a SpanRef>,
}

/// Run one turn: stream the assistant response, then execute the tool batch
/// it produced.
///
/// A provider failure (after retries) becomes an assistant message with
/// [`StopReason::Error`] and the failure's text as `error_message`, closed on
/// the event feed with `MessageEnd` (preceded by a `MessageStart` when the
/// failed attempt never opened one). An errored or aborted response runs no
/// tools; a response cut off at the output token limit fails every tool call
/// it carries instead of executing it.
async fn run_turn_batch(
    stream_fn: &SharedStreamFn,
    context: &AgentContext,
    config: &LoopConfig,
    executor: Option<&Arc<dyn ToolExecutor>>,
    hooks: &AgentHookAdapter,
    signal: &CancellationToken,
    sinks: TurnSinks<'_>,
) -> TurnBatch {
    let failed_attempt: Mutex<Option<AssistantMessage>> = Mutex::new(None);
    let request = request_context(context);
    let (message, error) = match stream_assistant_response_with_retry(
        stream_fn,
        &request,
        config,
        hooks,
        signal,
        sinks,
        &failed_attempt,
    )
    .await
    {
        Ok(message) => (message, None),
        Err(error) => {
            let closed = failed_attempt.lock().take();
            let message = match closed {
                // The failed attempt already closed its streamed message.
                Some(message) => message,
                None => {
                    let message = error_assistant_message(&config.model.id, Vec::new(), &error);
                    emit_event(
                        sinks.observer,
                        AgentEvent::MessageStart {
                            message: Message {
                                role: Role::Assistant,
                                content: Vec::new(),
                                model: Some(message.model.clone()),
                            },
                        },
                    );
                    let mut message = message;
                    end_message(hooks, sinks.observer, &mut message).await;
                    message
                }
            };
            (message, Some(error))
        }
    };

    if matches!(message.stop_reason, StopReason::Error | StopReason::Aborted) {
        return TurnBatch {
            message,
            tool_results: Vec::new(),
            terminate: false,
            error,
        };
    }

    let batch = if message.stop_reason == StopReason::MaxTokens {
        fail_truncated_tool_calls(sinks.observer, &message)
    } else {
        let ctx = ToolBatchContext {
            executor,
            tools: &context.tools,
            hooks,
            signal,
            observer: sinks.observer,
            telemetry: sinks.telemetry,
        };
        execute_tool_calls(ctx, &message, config.tool_execution).await
    };
    TurnBatch {
        message,
        tool_results: batch.results,
        terminate: batch.terminate,
        error,
    }
}

/// The context a provider request carries.
///
/// Upstream drops every errored or aborted assistant message from a request
/// (`transformMessages`). The Rust log carries no stop reason, so the shape
/// that is always invalid on the wire — an assistant message without content,
/// which is what a failed or aborted turn that produced nothing persists as
/// (and what a resumed session replays) — is dropped here. Borrowed unchanged
/// in the common case, so a long session pays no copy.
fn request_context(context: &AgentContext) -> std::borrow::Cow<'_, AgentContext> {
    let empty_assistant =
        |message: &Message| message.role == Role::Assistant && message.content.is_empty();
    if !context.messages.iter().any(empty_assistant) {
        return std::borrow::Cow::Borrowed(context);
    }
    let mut request = context.clone();
    request.messages.retain(|message| !empty_assistant(message));
    std::borrow::Cow::Owned(request)
}

/// The assistant message a failed provider call is reported as (upstream
/// `stopReason: "error"` + `errorMessage`).
fn error_assistant_message(
    model: &str,
    content: Vec<Content>,
    error: &AgentError,
) -> AssistantMessage {
    AssistantMessage {
        model: model.to_string(),
        content,
        stop_reason: StopReason::Error,
        usage: pi_protocol::Usage::default(),
        error_message: Some(error.message_text()),
    }
}

/// Close an attempt that failed after its message started: emit the partial
/// message as an error `MessageEnd` and park it in `failed_attempt`, so the
/// turn reports it instead of synthesizing a second message.
async fn close_failed_attempt(
    hooks: &AgentHookAdapter,
    observer: Option<&EventObserver>,
    partial: Option<AssistantMessage>,
    failed_attempt: &Mutex<Option<AssistantMessage>>,
    error: AgentError,
) -> AgentError {
    if let Some(partial) = partial {
        let mut message = error_assistant_message(&partial.model, partial.content, &error);
        end_message(hooks, observer, &mut message).await;
        *failed_attempt.lock() = Some(message);
    }
    error
}

/// Close an assistant message: give `message_end` handlers the chance to
/// replace its content (upstream `emitMessageEnd`, same role only), then emit
/// `MessageEnd`. The extension event is delivered here — not by the event
/// fan-out — because the replacement must land before anyone sees the final
/// message.
async fn end_message(
    hooks: &AgentHookAdapter,
    observer: Option<&EventObserver>,
    message: &mut AssistantMessage,
) {
    if let Some(content) = hooks.invoke_message_end(message).await {
        message.content = content;
    }
    emit_event(
        observer,
        AgentEvent::MessageEnd {
            message: message.clone(),
        },
    );
}

/// Stream one assistant response, retrying transient provider failures when
/// the loop's [`RetryPolicy`] allows it.
///
/// The retry loop wraps the *whole* `pi.ai.request` span, so a retried attempt
/// opens its own span and re-emits `MessageStart` / deltas after the failed
/// attempt closed its message with an error `MessageEnd` — a failed attempt
/// is not rolled back, exactly like upstream (which surfaces the failed
/// message and then restarts the turn). A policy that is disabled returns the
/// first response unchanged.
///
/// `failed_attempt` holds the error message the *last* attempt closed on the
/// feed, if it failed after its message started (each attempt resets it).
async fn stream_assistant_response_with_retry(
    stream_fn: &SharedStreamFn,
    context: &AgentContext,
    config: &LoopConfig,
    hooks: &AgentHookAdapter,
    signal: &CancellationToken,
    sinks: TurnSinks<'_>,
    failed_attempt: &Mutex<Option<AssistantMessage>>,
) -> Result<AssistantMessage, AgentError> {
    let policy = config.retry;
    if !policy.enabled {
        return stream_assistant_response(
            stream_fn,
            context,
            config,
            hooks,
            signal,
            sinks,
            failed_attempt,
        )
        .await;
    }
    // Upstream's `auto_retry_start` / `auto_retry_end` ride the same
    // observer as every other loop event.
    let callbacks = sinks.observer.map(|observer| {
        let on_scheduled = observer.clone();
        let on_finished = observer.clone();
        RetryCallbacks {
            on_retry_scheduled: Some(Arc::new(move |attempt, max_attempts, delay_ms, error| {
                on_scheduled(AgentEvent::AutoRetryStart {
                    attempt,
                    max_attempts,
                    delay_ms,
                    error_message: error.to_string(),
                });
            })),
            on_retry_attempt_start: None,
            on_retry_finished: Some(Arc::new(move |success, attempt, final_error| {
                on_finished(AgentEvent::AutoRetryEnd {
                    success,
                    attempt,
                    final_error: final_error.map(str::to_string),
                });
            })),
        }
    });
    retry_assistant_call(
        || {
            stream_assistant_response(
                stream_fn,
                context,
                config,
                hooks,
                signal,
                sinks,
                failed_attempt,
            )
        },
        Some(&policy),
        &config.model.id,
        signal,
        config.retry_control.as_deref(),
        callbacks.as_ref(),
    )
    .await
}

/// Stream a single assistant response, wrapping it in a `pi.ai.request` span
/// when a telemetry parent is installed.
async fn stream_assistant_response(
    stream_fn: &SharedStreamFn,
    context: &AgentContext,
    config: &LoopConfig,
    hooks: &AgentHookAdapter,
    signal: &CancellationToken,
    sinks: TurnSinks<'_>,
    failed_attempt: &Mutex<Option<AssistantMessage>>,
) -> Result<AssistantMessage, AgentError> {
    let Some(parent) = sinks.telemetry else {
        return stream_assistant_events(
            stream_fn,
            context,
            config,
            hooks,
            signal,
            sinks.observer,
            failed_attempt,
        )
        .await;
    };
    let options = SpanOptions::new(span_name::AI_REQUEST)
        .with_attribute(attribute_name::AI_OPERATION, "stream")
        .with_attribute(
            attribute_name::AI_PROVIDER,
            config.model.provider.to_string(),
        )
        .with_attribute(attribute_name::AI_MODEL, config.model.id.clone())
        .with_attribute(
            attribute_name::AI_API,
            crate::telemetry::api_name(config.model.api),
        )
        .with_attribute(attribute_name::AI_STREAMING, true);
    parent
        .start_span_with(options, |span| async move {
            match stream_assistant_events(
                stream_fn,
                context,
                config,
                hooks,
                signal,
                sinks.observer,
                failed_attempt,
            )
            .await
            {
                Ok(message) => {
                    span.set_attributes(response_attributes(&message));
                    Ok(message)
                }
                Err(error) => {
                    span.set_attributes(request_error_attributes(&error));
                    Err(error)
                }
            }
        })
        .await
}

/// Stream a single assistant response from the provider, forwarding each
/// provider event to the observer at the moment it arrives and folding the
/// stream into the final [`AssistantMessage`].
///
/// The observer sees `MessageStart` on `AssistantMessageEvent::Start`, one
/// `MessageUpdate` per `TextDelta` / `ThinkingDelta` / `ToolCallDelta`, and a
/// single `MessageEnd` once the message is assembled.
///
/// **Cancellation.** `signal` is raced against the provider stream: the
/// moment it is cancelled the read loop stops and the response body is
/// dropped, which closes the connection (upstream aborts the `fetch` the
/// same way). The partial message closes with `StopReason::Aborted`, so the
/// TUI renders its `⏹ aborted` rail instead of a half-finished answer that
/// looks complete. A signal that fires after `Done` is ignored — the turn
/// was already over.
///
/// **Failure paths.** A `Stream` / `Provider` error returns `Err` so the
/// retry layer can classify it. When the message had already started, the
/// partial message is first closed with an error `MessageEnd` and parked in
/// `failed_attempt`; [`run_turn_batch`] turns a final failure into the turn's
/// error message either way, so the sequence always ends with `TurnEnd`.
async fn stream_assistant_events(
    stream_fn: &SharedStreamFn,
    context: &AgentContext,
    config: &LoopConfig,
    hooks: &AgentHookAdapter,
    signal: &CancellationToken,
    observer: Option<&EventObserver>,
    failed_attempt: &Mutex<Option<AssistantMessage>>,
) -> Result<AssistantMessage, AgentError> {
    *failed_attempt.lock() = None;
    let mut options = pi_ai::SimpleStreamOptions::default();
    // Upstream `Agent` passes `reasoning: level === "off" ? undefined :
    // level`; each adapter clamps it to the model and encodes it on the wire.
    // The session id for prompt caching comes from `pi_ai::http`'s process
    // session id when unset here.
    options.reasoning = config.thinking_level.filter(|level| level.is_reasoning());
    // Upstream `before_provider_request` / `before_provider_headers`: fired
    // around the provider call so a plugin can rewrite the wire payload or
    // inject headers (`packages/coding-agent/src/core/sdk.ts:320-360`).
    //
    // Remaining fidelity gap (`docs/LUM1432_EXTENSION_EVENTS.md`): the Rust
    // `StreamFn` takes a typed `Context` and the `pi-ai` adapters build their
    // own HTTP body from a credential + base URL, so a handler cannot rewrite
    // the provider wire payload or see the real header map. What this seam
    // *can* carry is applied below: the payload is the request descriptor
    // (`systemPrompt`, `messages`, `temperature`, `maxTokens`) and a rewrite of
    // those fields affects this request only; headers a handler returns are
    // merged into `SimpleStreamOptions::headers`.
    // The wire payload exists only for a registered lifecycle hook.
    // Building it serialises the whole conversation — system prompt plus every
    // message — so on a long session it is megabytes of JSON per provider
    // call, spent on a value that is dropped when no extension is listening.
    // Skipping the build (not the invoke) is behaviour-preserving: with no
    // hook registered the adapter returns the payload unchanged and the
    // headers map has nothing to add to.
    let hook_start = std::time::Instant::now();
    let mut patched_context: Option<AgentContext> = None;
    if hooks.has_lifecycle() {
        let messages_value =
            serde_json::to_value(&context.messages).unwrap_or(serde_json::Value::Null);
        let payload = serde_json::json!({
            "model": {
                "id": config.model.id,
                "provider": config.model.provider.to_string(),
            },
            "systemPrompt": context.system_prompt,
            "messages": messages_value.clone(),
            "temperature": options.temperature,
            "maxTokens": options.max_tokens,
        });
        let rewritten = hooks.invoke_before_provider_request(payload).await;
        // The payload is this port's own request descriptor, not a provider
        // wire body, so only the fields it defines can be honoured: system
        // prompt, messages, temperature and max tokens. Anything else a
        // handler adds is ignored (see the fidelity gap above).
        if let Some(prompt) = rewritten.get("systemPrompt").and_then(|v| v.as_str()) {
            if prompt != context.system_prompt {
                patched_context
                    .get_or_insert_with(|| context.clone())
                    .system_prompt = prompt.to_string();
            }
        }
        if let Some(messages) = rewritten.get("messages") {
            if *messages != messages_value {
                if let Ok(messages) = serde_json::from_value::<Vec<Message>>(messages.clone()) {
                    patched_context
                        .get_or_insert_with(|| context.clone())
                        .messages = messages;
                }
            }
        }
        if let Some(temperature) = rewritten.get("temperature").and_then(|v| v.as_f64()) {
            options.temperature = Some(temperature as f32);
        }
        if let Some(max_tokens) = rewritten.get("maxTokens").and_then(|v| v.as_u64()) {
            options.max_tokens = u32::try_from(max_tokens).ok();
        }
        // Headers a handler adds are sent with the request; `null` suppresses
        // a provider default header of that name.
        let headers = hooks
            .invoke_before_provider_headers(serde_json::Map::new())
            .await;
        for (name, value) in headers {
            match value {
                serde_json::Value::String(value) => {
                    options.headers.insert(name, Some(value));
                }
                serde_json::Value::Null => {
                    options.headers.insert(name, None);
                }
                _ => {}
            }
        }
    }
    let context: &AgentContext = patched_context.as_ref().unwrap_or(context);
    let hook_ms = hook_start.elapsed().as_secs_f64() * 1000.0;
    // `pi_perf`: the three provider phases that decide how a turn *feels*.
    // `hook` is pre-request extension dispatch, `open` is the call until the
    // response head arrives, `ttft` is the call until the first event. Each
    // warns on its own so a slow session names the phase, not just the turn.
    let open_start = std::time::Instant::now();
    // The open phase is raced against both the cancel signal and
    // `PROVIDER_OPEN_TIMEOUT`. A cancel here produces the same aborted message
    // the stream loop produces for a cancel mid-response, so the caller (and
    // `retry_assistant_call`, which never retries an aborted message) needs no
    // new case.
    let open_fut = stream_fn.stream_simple(&config.model, context, &options);
    futures::pin_mut!(open_fut);
    let open_signal = signal.clone();
    let open_cancel = open_signal.cancelled();
    futures::pin_mut!(open_cancel);
    let mut stream = match tokio::time::timeout(
        PROVIDER_OPEN_TIMEOUT,
        futures::future::select(open_fut, open_cancel),
    )
    .await
    {
        Ok(futures::future::Either::Left((result, _))) => match result {
            Ok(stream) => {
                hooks.invoke_after_provider_response(true).await;
                stream
            }
            Err(err) => {
                hooks.invoke_after_provider_response(false).await;
                return Err(AgentError::Stream(err.to_string()));
            }
        },
        Ok(futures::future::Either::Right(((), _))) => {
            hooks.invoke_after_provider_response(false).await;
            // Nothing started, so there is no stream on screen to close — the
            // same reason the loop skips `MessageEnd` for a cancel that beats
            // the first event.
            return Ok(AssistantMessage {
                model: config.model.id.clone(),
                content: Vec::new(),
                stop_reason: StopReason::Aborted,
                usage: pi_protocol::Usage::default(),
                error_message: None,
            });
        }
        Err(_elapsed) => {
            hooks.invoke_after_provider_response(false).await;
            return Err(AgentError::Stream(format!(
                "provider did not open a response within {}s",
                PROVIDER_OPEN_TIMEOUT.as_secs()
            )));
        }
    };
    let open_ms = open_start.elapsed().as_secs_f64() * 1000.0;
    tracing::info!(
        target: "pi_perf",
        provider = %config.model.provider,
        model = %config.model.id,
        hook_ms = format_args!("{hook_ms:.1}"),
        open_ms = format_args!("{open_ms:.1}"),
        "provider call"
    );
    if open_ms > SLOW_PROVIDER_PHASE_MS {
        // Debug, not warn: upstream prints nothing for a slow provider, and a
        // warn reaches the default stderr subscriber in print mode.
        tracing::debug!(
            target: "pi_perf",
            provider = %config.model.provider,
            open_ms = format_args!("{open_ms:.1}"),
            hook_ms = format_args!("{hook_ms:.1}"),
            "slow provider open"
        );
    }
    let first_event_at = std::time::Instant::now();
    let mut ttft_ms: Option<f64> = None;

    let mut final_message: Option<AssistantMessage> = None;
    // `Done` closes the message; a stream that ends without one (e.g. after
    // `Aborted`) still owes consumers a `MessageEnd`.
    let mut message_ended = false;
    // Which delta kinds the provider actually streamed — see
    // [`emit_unstreamed_content`].
    let mut saw_text_delta = false;
    let mut saw_tool_call_delta = false;
    // Race every stream read against the turn's cancel signal, with the
    // stream taking priority: `select` polls it first, so an event the
    // provider has already delivered is consumed rather than dropped. What a
    // cancel actually interrupts is the *wait* — the stream pending on the
    // network — which is exactly the state an Esc lands in mid-response.
    let abort = signal.clone();
    let mut aborted = false;
    loop {
        let next_fut = stream.next();
        futures::pin_mut!(next_fut);
        let cancel_fut = abort.cancelled();
        futures::pin_mut!(cancel_fut);
        let next = match futures::future::select(next_fut, cancel_fut).await {
            futures::future::Either::Left((value, _)) => value,
            futures::future::Either::Right(((), _)) => {
                aborted = true;
                break;
            }
        };
        let Some(event) = next else {
            break;
        };
        if ttft_ms.is_none() {
            let first = first_event_at.elapsed().as_secs_f64() * 1000.0;
            ttft_ms = Some(first);
            tracing::info!(
                target: "pi_perf",
                ttft_ms = format_args!("{first:.1}"),
                "provider first event"
            );
            if first > SLOW_PROVIDER_PHASE_MS {
                tracing::debug!(
                    target: "pi_perf",
                    ttft_ms = format_args!("{first:.1}"),
                    open_ms = format_args!("{open_ms:.1}"),
                    "slow provider time-to-first-event"
                );
            }
        }
        let event = match event {
            Ok(event) => event,
            Err(err) => {
                return Err(close_failed_attempt(
                    hooks,
                    observer,
                    final_message.take(),
                    failed_attempt,
                    AgentError::Stream(err.to_string()),
                )
                .await);
            }
        };
        // Upstream `provider_stream_event`: every stream event, before the
        // loop folds it into the message.
        hooks
            .invoke_provider_stream_event(&config.model, &event)
            .await;
        match event {
            AssistantMessageEvent::Start { model } => {
                final_message = Some(AssistantMessage {
                    model: model.clone(),
                    content: Vec::new(),
                    stop_reason: StopReason::Empty,
                    usage: pi_protocol::Usage::default(),
                    error_message: None,
                });
                emit_event(
                    observer,
                    AgentEvent::MessageStart {
                        message: Message {
                            role: Role::Assistant,
                            content: Vec::new(),
                            model: Some(model.clone()),
                        },
                    },
                );
            }
            AssistantMessageEvent::Done {
                content,
                stop_reason,
                usage,
            } => {
                if let Some(message) = final_message.as_mut() {
                    message.content = content;
                    message.stop_reason = stop_reason;
                    message.usage = usage;
                } else {
                    final_message = Some(AssistantMessage {
                        model: config.model.id.clone(),
                        content,
                        stop_reason,
                        usage,
                        error_message: None,
                    });
                }
                if let Some(message) = final_message.as_mut() {
                    // One place prices every turn: the loop knows the model
                    // that was *requested*, which is what the catalog prices,
                    // while a provider adapter only sees the id the server
                    // echoed back and has no rate table. A model with no
                    // published rate keeps a zeroed cost rather than a
                    // guess.
                    message.usage.cost =
                        pi_ai::providers::registry::usage_cost(&config.model, &message.usage);
                }
                if let Some(message) = final_message.as_mut() {
                    emit_unstreamed_content(observer, message, saw_text_delta, saw_tool_call_delta);
                    end_message(hooks, observer, message).await;
                    message_ended = true;
                }
            }
            AssistantMessageEvent::Error { message } => {
                return Err(close_failed_attempt(
                    hooks,
                    observer,
                    final_message.take(),
                    failed_attempt,
                    AgentError::Provider(message),
                )
                .await);
            }
            AssistantMessageEvent::Aborted => {
                if let Some(message) = final_message.as_mut() {
                    message.stop_reason = StopReason::Aborted;
                }
            }
            // Deltas are forwarded verbatim — the loop no longer collapses
            // the stream into the final message only (Stage 40). Text is also
            // folded into the in-progress message so an aborted turn keeps the
            // partial answer instead of logging an empty assistant message;
            // `Done` replaces the content wholesale, so streaming providers
            // that send both a delta run and a full message are unaffected.
            AssistantMessageEvent::TextDelta { delta } => {
                saw_text_delta = true;
                if let Some(message) = final_message.as_mut() {
                    match message.content.last_mut() {
                        Some(Content::Text(text)) => text.text.push_str(&delta),
                        _ => message.content.push(Content::text(delta.clone())),
                    }
                }
                emit_event(
                    observer,
                    AgentEvent::MessageUpdate(AssistantMessageUpdate::TextDelta { delta }),
                );
            }
            // Block boundaries (`*_start` / `*_end`, with their `partial`
            // snapshots) add nothing the loop does not already derive from
            // the deltas and the final `Done`.
            AssistantMessageEvent::TextStart { .. }
            | AssistantMessageEvent::TextEnd { .. }
            | AssistantMessageEvent::ThinkingStart { .. }
            | AssistantMessageEvent::ThinkingEnd { .. }
            | AssistantMessageEvent::ToolCallStart { .. }
            | AssistantMessageEvent::ToolCallEnd { .. } => {}
            AssistantMessageEvent::ThinkingDelta { delta } => {
                emit_event(
                    observer,
                    AgentEvent::MessageUpdate(AssistantMessageUpdate::ThinkingDelta { delta }),
                );
            }
            AssistantMessageEvent::ToolCallDelta {
                index,
                id,
                name,
                arguments_delta,
            } => {
                saw_tool_call_delta = true;
                emit_event(
                    observer,
                    AgentEvent::MessageUpdate(AssistantMessageUpdate::ToolCallDelta {
                        index,
                        id,
                        name,
                        arguments_delta,
                    }),
                );
            }
        }
    }

    // A cancel that beat the provider's `Done` closes the message as aborted.
    // (`message_ended` means the turn finished first; that message stands.)
    if aborted && !message_ended {
        let started = final_message.is_some();
        let mut message = final_message.take().unwrap_or_else(|| AssistantMessage {
            model: config.model.id.clone(),
            content: Vec::new(),
            stop_reason: StopReason::Aborted,
            usage: pi_protocol::Usage::default(),
            error_message: None,
        });
        message.stop_reason = StopReason::Aborted;
        // Only a message that actually started has a stream on screen to close.
        if started {
            end_message(hooks, observer, &mut message).await;
        }
        return Ok(message);
    }

    let mut message = final_message.ok_or_else(|| {
        AgentError::Stream("provider stream closed without a Start or Done event".into())
    })?;
    if !message_ended {
        end_message(hooks, observer, &mut message).await;
    }
    tracing::info!(
        target: "pi_perf",
        stream_ms = format_args!("{:.1}", first_event_at.elapsed().as_secs_f64() * 1000.0),
        stop_reason = ?message.stop_reason,
        "provider stream closed"
    );
    Ok(message)
}

/// Emit `MessageUpdate`s for message content the provider delivered only in
/// its final `Done` event.
///
/// This is a **compatibility backfill, not a streaming path**: real providers
/// stream their deltas, which are forwarded one by one above, and
/// `saw_*_delta` then suppresses the corresponding backfill. It is needed
/// because `pi-ai`'s `FauxProvider` emits `Start` + `Done` only (out of scope
/// this round), while delta-driven consumers render text exclusively from
/// `MessageUpdate` — without it a faux turn would render as empty in
/// `pi-coding-agent`'s print mode and in the TUI.
///
/// The backfill runs immediately before `MessageEnd`, so it never reorders
/// the event sequence, and it only fires for a delta kind the provider never
/// emitted at all — a partially streamed message is never re-emitted in full.
fn emit_unstreamed_content(
    observer: Option<&EventObserver>,
    message: &AssistantMessage,
    saw_text_delta: bool,
    saw_tool_call_delta: bool,
) {
    for (index, block) in message.content.iter().enumerate() {
        let update = match block {
            Content::Text(text) if !saw_text_delta && !text.text.is_empty() => {
                Some(AssistantMessageUpdate::TextDelta {
                    delta: text.text.clone(),
                })
            }
            Content::ToolCall(call) if !saw_tool_call_delta => {
                Some(AssistantMessageUpdate::ToolCallDelta {
                    index: index as u32,
                    id: Some(call.id.clone()),
                    name: Some(call.name.clone()),
                    arguments_delta: Some(call.arguments.to_string()),
                })
            }
            _ => None,
        };
        if let Some(update) = update {
            emit_event(observer, AgentEvent::MessageUpdate(update));
        }
    }
}
