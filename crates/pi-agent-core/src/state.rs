//! Agent state — system prompt, model, and message log.

use std::collections::BTreeSet;
use std::sync::Arc;

use pi_ai::stream::SharedStreamFn;
use pi_protocol::{Context, Message, Model, ToolDefinition, ToolExecutionMode};
use pi_telemetry::TelemetryContext;

use crate::events::{AgentEvent, AssistantMessageUpdate};
use crate::retry::{RetryControl, RetryPolicy};
use crate::tools::ToolExecutor;

/// Runtime configuration that is fixed for the lifetime of an [`Agent`](crate::Agent).
#[derive(Clone)]
pub struct AgentConfig {
    /// Streaming implementation. `Models::stream_simple` from `pi-ai` satisfies this.
    pub stream_fn: SharedStreamFn,
    /// Default model the agent picks when none is supplied at call time.
    pub model: Model,
    /// Optional tool executor. When set, the loop advertises
    /// [`ToolExecutor::definitions`] on every turn and dispatches each tool
    /// call to it. `None` advertises no tools; a tool call the model makes
    /// anyway fails as `Tool <name> not found`.
    pub tool_executor: Option<Arc<dyn ToolExecutor>>,
    /// How the loop dispatches a batch of tool calls that contains no
    /// `Sequential` tool.
    ///
    /// Mirrors `AgentLoopConfig.toolExecution` in
    /// `packages/agent/src/types.ts`: [`ToolExecutionMode::Parallel`] (the
    /// default) runs the batch's calls concurrently, while
    /// [`ToolExecutionMode::Sequential`] forces one call at a time no matter
    /// what the tools declare. A batch that contains a tool whose
    /// [`ToolExecutor::execution_mode`] is `Sequential` is serialized
    /// regardless of this setting.
    pub tool_execution: ToolExecutionMode,
    /// Optional telemetry parent for the spans the loop emits.
    ///
    /// `None` (the default) records nothing and adds no work to the hot
    /// path. When set, every [`AgentLoop::run`](crate::AgentLoop::run)
    /// invocation emits `pi.harness.run`, each turn emits `pi.harness.turn`,
    /// each provider call emits `pi.ai.request` and each tool call emits
    /// `pi.harness.tool`; see [`crate::telemetry`] for the vocabulary.
    pub telemetry: Option<Arc<dyn TelemetryContext>>,
    /// Agent-level retry budget for the assistant call.
    ///
    /// Mirrors `settings.retry` in the TypeScript build: when enabled and a
    /// provider attempt fails with a transient error (429/5xx, transport
    /// drop, premature stream ending — see
    /// [`is_retryable_error_message`](crate::is_retryable_error_message)), the
    /// loop retries the assistant call with exponential backoff, up to
    /// `max_retries` times. Quota / billing exhaustion is never retried.
    ///
    /// [`RetryPolicy::default`] holds the upstream defaults (enabled, 3
    /// retries, 2 s base, 60 s cap); [`RetryPolicy::disabled`] turns the loop
    /// into a passthrough.
    pub retry: RetryPolicy,
    /// Handle a host uses to cancel a retry that is waiting out its backoff,
    /// without ending the turn. `None` leaves `abort_retry` with nothing to
    /// cancel.
    pub retry_control: Option<Arc<RetryControl>>,
}

impl AgentConfig {
    /// Tool definitions this configuration advertises to the model.
    ///
    /// Returns an empty list when no executor is registered, preserving the
    /// pre-tool-execution behaviour.
    pub fn tool_definitions(&self) -> Vec<ToolDefinition> {
        self.tool_executor
            .as_ref()
            .map(|executor| executor.definitions())
            .unwrap_or_default()
    }
}

/// Mutable agent state — what changes between turns.
#[derive(Debug, Clone, Default)]
pub struct AgentState {
    /// System prompt.
    pub system_prompt: String,
    /// Conversation log.
    pub messages: Vec<Message>,
    /// Optional per-turn override.
    pub model_override: Option<Model>,
    /// The tool allowlist, in the caller's order, or `None` for "everything
    /// the executor defines".
    ///
    /// This is upstream's `agent.state.tools` (`agent-session.ts:976` assigns
    /// it directly), and it lives in the **state** rather than the config
    /// for the reason upstream puts it there: the list changes between turns
    /// and while a turn runs, and the config is the part of the agent the
    /// host supplies once. A command handler that narrows the list mid-turn
    /// — which ten installed packages do through `pi.setActiveTools` — has
    /// no way to reach a config the running loop already holds.
    ///
    /// `None` and `Some(vec![])` are different states and must stay so: the
    /// first shows the model every tool, the second shows it none. A host
    /// that has not narrowed anything wants the first.
    ///
    /// Names this agent cannot run are kept here and skipped when the list
    /// is resolved, matching `setActiveToolsByName`'s registry lookup
    /// (`agent-session.ts:966-976`): a tool registered a moment after the
    /// call becomes visible without the host re-issuing it.
    pub active_tools: Option<Vec<String>>,
    /// True while a run is in flight (upstream `AgentState.isStreaming`).
    ///
    /// A run borrows the agent mutably, so a reader of this field only ever
    /// sees the post-run value; a host that needs the live value reads
    /// [`AgentLoop::run_status`](crate::AgentLoop::run_status) instead.
    pub is_streaming: bool,
    /// The message currently streaming, if any (upstream
    /// `AgentState.streamingMessage`). `None` outside a run.
    pub streaming_message: Option<Message>,
    /// Ids of tool calls that started and have not finished yet (upstream
    /// `AgentState.pendingToolCalls`). Empty outside a run.
    pub pending_tool_calls: BTreeSet<String>,
    /// Error text of the last turn that ended with an error (upstream
    /// `AgentState.errorMessage`). Cleared when the next run starts.
    pub error_message: Option<String>,
}

/// Live run-time view of an agent — the four runtime fields of upstream's
/// `AgentState`, reduced from the event feed while a run is in flight.
///
/// [`AgentLoop::run_status`](crate::AgentLoop::run_status) hands out a
/// shared handle to it, which is readable while the run holds the agent;
/// the same values are copied onto [`AgentState`] when the run ends.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentRunStatus {
    /// True while a run is in flight.
    pub is_streaming: bool,
    /// The message currently streaming, if any. Text deltas are folded in.
    pub streaming_message: Option<Message>,
    /// Ids of tool calls that started and have not finished yet.
    pub pending_tool_calls: BTreeSet<String>,
    /// Error text of the last turn that ended with an error.
    pub error_message: Option<String>,
}

impl AgentRunStatus {
    /// Fold one event into the status (upstream `Agent.processEvents`).
    pub fn reduce(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::MessageStart { message } => {
                self.streaming_message = Some(message.clone());
            }
            AgentEvent::MessageUpdate(AssistantMessageUpdate::TextDelta { delta }) => {
                if let Some(message) = self.streaming_message.as_mut() {
                    match message.content.last_mut() {
                        Some(pi_protocol::Content::Text(text)) => text.text.push_str(delta),
                        _ => message
                            .content
                            .push(pi_protocol::Content::text(delta.clone())),
                    }
                }
            }
            AgentEvent::MessageEnd { .. } | AgentEvent::AgentEnd { .. } => {
                self.streaming_message = None;
            }
            AgentEvent::ToolExecutionStart {
                call,
                parent_tool_call_id: None,
            } => {
                self.pending_tool_calls.insert(call.id.clone());
            }
            AgentEvent::ToolExecutionEnd {
                result,
                parent_tool_call_id: None,
                ..
            } => {
                self.pending_tool_calls.remove(&result.tool_call_id);
            }
            AgentEvent::TurnEnd { message, .. } => {
                if let Some(error) = message.error_message.as_ref() {
                    self.error_message = Some(error.clone());
                }
            }
            _ => {}
        }
    }
}

impl AgentState {
    /// Build the [`Context`] snapshot fed to the streaming layer.
    ///
    /// The tool list comes from the configuration's executor, so the model
    /// sees exactly the tools the loop can actually run.
    pub fn context(&self, config: &AgentConfig) -> Context {
        Context {
            system_prompt: self.system_prompt.clone(),
            messages: self.messages.clone(),
            tools: self.tool_definitions(config),
        }
    }

    /// The tools the model sees this turn, after the allowlist.
    ///
    /// Ordered by the allowlist rather than by the registry, because that
    /// is what `setActiveToolsByName` does: it iterates the **caller's**
    /// array and looks each name up (`agent-session.ts:966-976`). A
    /// `HashSet` here would make the model's view of tool order depend on
    /// hash iteration, which changes between runs.
    pub fn tool_definitions(&self, config: &AgentConfig) -> Vec<ToolDefinition> {
        let definitions = config.tool_definitions();
        let Some(allowed) = self.active_tools.as_ref() else {
            return definitions;
        };
        let mut resolved: Vec<ToolDefinition> = definitions
            .into_iter()
            .filter(|definition| allowed.contains(&definition.name))
            .collect();
        resolved.sort_by_key(|definition| {
            allowed
                .iter()
                .position(|name| *name == definition.name)
                .unwrap_or(usize::MAX)
        });
        resolved
    }

    /// The names the model can call right now — what
    /// `pi.getActiveTools()` reports.
    ///
    /// Resolved against the executor, so a name in
    /// [`active_tools`](Self::active_tools) that nothing defines is not in
    /// the answer. Upstream's `getActiveToolNames` reads the very list
    /// `setActiveToolsByName` built out of registry lookups, so the two
    /// cannot disagree: reporting a stale name would make an extension
    /// count a tool the model cannot call.
    pub fn active_tool_names(&self, config: &AgentConfig) -> Vec<String> {
        self.tool_definitions(config)
            .into_iter()
            .map(|definition| definition.name)
            .collect()
    }

    /// Narrow the allowlist — `pi.setActiveTools(names)`.
    ///
    /// An empty `names` turns every tool off, which is a real request an
    /// extension makes to stop a tool rather than a no-op.
    pub fn set_active_tools(&mut self, names: Vec<String>) {
        self.active_tools = Some(names);
    }

    /// Drop the allowlist so the model sees every tool the executor
    /// defines again.
    ///
    /// A separate method rather than `set_active_tools` taking
    /// `Option<Vec<String>>` because the two calls mean different things:
    /// one narrows, the other *undoes a narrowing*. A caller reaching for
    /// `None` is restoring the default, and making that a distinct verb
    /// keeps the two from being confused at the call site — and keeps the
    /// common case (`set_active_tools(names)`) free of an `Option` the
    /// extension API never exposes.
    pub fn clear_active_tools(&mut self) {
        self.active_tools = None;
    }

    /// Copy a run status onto the state's runtime fields.
    pub(crate) fn apply_run_status(&mut self, status: &AgentRunStatus) {
        self.is_streaming = status.is_streaming;
        self.streaming_message = status.streaming_message.clone();
        self.pending_tool_calls = status.pending_tool_calls.clone();
        self.error_message = status.error_message.clone();
    }

    /// Resolve the model for the next turn.
    pub fn model<'a>(&'a self, config: &'a AgentConfig) -> &'a Model {
        self.model_override.as_ref().unwrap_or(&config.model)
    }
}
