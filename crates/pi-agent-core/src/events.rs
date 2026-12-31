//! Agent event surface consumed by the TUI and the extension bridge.
//!
//! The variants mirror the `agent.subscribe` event union in
//! `packages/agent/src/agent.ts`. The agent emits these to subscribers
//! via the channel returned by [`Agent::subscribe`](crate::Agent::subscribe).
//!
//! `Serialize` / `Deserialize` are derived so the `wasm` module can hand
//! events to the JS host via `serde-wasm-bindgen`. The serde shape mirrors
//! the TypeScript discriminated union — `type` is a literal string tag
//! (`"turn_start"`, `"message_update"`, etc.) and the per-variant
//! payload follows.

use pi_protocol::{AssistantMessage, Message, SessionEntry, ToolCall, ToolResult};
use serde::{Deserialize, Serialize};

use crate::hooks::ThinkingLevel;

/// Per-event payload delivered to subscribers of an
/// [`Agent`](crate::Agent).
///
/// The full union aligns with the TS `agent.subscribe` surface:
///
/// * `TurnStart` / `TurnEnd` bracket a single assistant turn.
/// * `MessageStart` / `MessageUpdate` / `MessageEnd` bracket an
///   assistant message and stream text / thinking / tool-call deltas.
/// * `ToolExecutionStart` / `ToolExecutionUpdate` / `ToolExecutionEnd`
///   bracket the execution of a single tool call.
/// * `AgentStart` / `AgentEnd` bracket a single
///   [`Agent::prompt`](crate::Agent::prompt) call.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    /// An agent run started.
    ///
    /// Emitted once per [`Agent::prompt`](crate::Agent::prompt) (or
    /// `prompt_content`) call, before the run's first `TurnStart`. The
    /// extension runtime maps this onto upstream `agent_start`.
    AgentStart,

    /// An agent run finished.
    ///
    /// Emitted once per [`Agent::prompt`](crate::Agent::prompt) call after
    /// the run's final `TurnEnd` — including on the error path, where it
    /// precedes the `Error` event. `messages` is the message log the run
    /// left behind. The extension runtime maps this onto upstream
    /// `agent_end`.
    AgentEnd {
        /// Message log after the run.
        messages: Vec<Message>,
    },

    /// A new turn began.
    ///
    /// Fired after the loop has drained pending messages and is about to
    /// call the streaming layer.
    TurnStart,

    /// A message started streaming.
    ///
    /// Followed by zero or more `MessageUpdate` events and a single
    /// [`AgentEvent::MessageEnd`] for an assistant message. Carries the whole
    /// message rather than a model string because upstream's `message_start`
    /// does (`packages/agent/src/types.ts`), and because the same event shape
    /// has to describe a user or tool-result message on the wire.
    ///
    /// For an assistant message the payload is the *opening snapshot*: the
    /// model with empty content, exactly like upstream's
    /// `{ ...partialMessage }` at `agent-loop.ts:321`.
    MessageStart {
        /// The message that started. Empty content for an assistant message.
        message: Message,
    },

    /// Incremental assistant message update.
    ///
    /// Carries the latest text delta, thinking delta, or tool-call
    /// delta. Tool-call deltas with the same `index` belong to the same
    /// tool call; the TUI appends them in `index` order.
    MessageUpdate(AssistantMessageUpdate),

    /// Assistant message finished streaming.
    ///
    /// `message` carries the final `AssistantMessage` as the provider
    /// produced it. The TUI uses it to swap the streaming placeholder
    /// for the final block.
    MessageEnd {
        /// Final message produced by the provider.
        message: AssistantMessage,
    },

    /// Tool execution started.
    ToolExecutionStart {
        /// Tool call about to run.
        call: ToolCall,
        /// Id of the model-issued call that made this one through
        /// `ctx.executeTool()` (upstream `parentToolCallId`); `None` for
        /// calls the model issued.
        parent_tool_call_id: Option<String>,
    },

    /// A tool-result message entered the conversation log.
    ///
    /// User prompts already have [`AgentEvent::UserMessage`]; this is the
    /// tool-result half of the pair. Both exist so the wire can emit
    /// upstream's `message_start` / `message_end` around **every** message
    /// role (`agent-loop.ts:801-802` brackets a tool result the same way it
    /// brackets a user prompt), which is what lets a consumer rebuild a
    /// transcript from the event stream alone.
    ToolResultMessage(Message),

    /// Incremental tool execution update.
    ///
    /// Today the agent emits a single `ToolExecutionUpdate` with the
    /// latest stdout/stderr text the tool produced; Stage 5 may switch
    /// to a richer streaming surface.
    ToolExecutionUpdate {
        /// Tool call the update belongs to.
        tool_call_id: String,
        /// Tool the call was made against. Upstream's
        /// `tool_execution_update` repeats it on every frame; carrying it
        /// here is what lets the wire emit the upstream shape without a side
        /// table of in-flight calls.
        tool_name: String,
        /// New partial output the tool produced.
        delta: String,
        /// Upstream `parentToolCallId`, see [`AgentEvent::ToolExecutionStart`].
        parent_tool_call_id: Option<String>,
    },

    /// Tool execution finished.
    ToolExecutionEnd {
        /// Final tool result.
        result: ToolResult,
        /// Tool the call was made against, for the same reason as
        /// [`AgentEvent::ToolExecutionUpdate::tool_name`].
        tool_name: String,
        /// Wall-clock duration in milliseconds.
        duration_ms: u64,
        /// Upstream `parentToolCallId`, see [`AgentEvent::ToolExecutionStart`].
        parent_tool_call_id: Option<String>,
    },

    /// Turn finished — emitted once per turn, regardless of stop reason.
    ///
    /// A turn whose provider call failed ends here too, with a `message`
    /// whose `stop_reason` is `Error` and whose `error_message` carries the
    /// failure (upstream `turn_end` after `stopReason: "error"`).
    TurnEnd {
        /// Final assistant message of the turn.
        message: AssistantMessage,
        /// Tool result messages produced during the turn.
        tool_results: Vec<Message>,
    },

    /// A user message was enqueued at the start of a turn — a prompt, or a
    /// steering / follow-up message the loop injected.
    UserMessage(Message),

    /// The agent run settled: every turn it started is finished and no
    /// further event will arrive until the next prompt.
    ///
    /// Emitted after [`AgentEvent::AgentEnd`] on every exit path, including
    /// the error one. Upstream's `agent_settled`
    /// (`core/agent-session.ts:628`) is what a client waits on to know it may
    /// send its next command; without it a consumer that only watches
    /// `agent_end` can race a retry into a turn that is still live.
    AgentSettled,

    /// The steering / follow-up queues changed.
    ///
    /// Upstream emits this after every mutation of either queue
    /// (`core/agent-session.ts:592`), which is what lets a client render
    /// "3 queued" without polling. The two lists carry the raw prompt
    /// strings, matching upstream's `readonly string[]`.
    ///
    /// Emitted on every push through [`AgentQueues`](crate::AgentQueues) /
    /// [`AgentLoop::push_follow_up`](crate::AgentLoop::push_follow_up) /
    /// [`AgentLoop::push_steering`](crate::AgentLoop::push_steering) and
    /// whenever the loop drains a queue into a turn.
    QueueUpdate {
        /// Prompts queued to be injected at the next turn boundary.
        steering: Vec<String>,
        /// Prompts queued to run as the *next* turn.
        follow_up: Vec<String>,
    },

    /// A compaction started.
    ///
    /// `reason` is upstream's `"manual" | "threshold" | "overflow"`
    /// union: `/compact`, the context-window budget tripping, or the
    /// provider reporting an overflow.
    CompactionStart {
        /// What triggered the compaction.
        reason: CompactionReason,
    },

    /// A compaction finished.
    ///
    /// `aborted` separates "the user hit escape" from "the summariser
    /// failed" — both leave `result` empty, and a client that only reads
    /// `result` cannot tell a deliberate cancel from a bug.
    CompactionEnd {
        /// What triggered the compaction.
        reason: CompactionReason,
        /// The compaction entry that was written, when one was.
        result: Option<SessionEntry>,
        /// Whether the user cancelled it.
        aborted: bool,
    },

    /// The agent scheduled a retry of a failed assistant call
    /// (upstream `auto_retry_start`, `agent-session.ts:3809`).
    AutoRetryStart {
        /// 1-indexed retry attempt.
        attempt: u32,
        /// Retry budget (`retry.maxRetries`).
        max_attempts: u32,
        /// Backoff before the retried call, in milliseconds.
        delay_ms: u64,
        /// The error that triggered the retry.
        error_message: String,
    },

    /// The agent's retry loop ended (upstream `auto_retry_end`).
    AutoRetryEnd {
        /// Whether the retried call eventually succeeded.
        success: bool,
        /// Last retry attempt that was scheduled.
        attempt: u32,
        /// The error that ended the loop, when it ended on one.
        final_error: Option<String>,
    },

    /// A summarization (compaction / branch summary) retry was scheduled
    /// (upstream `summarization_retry_scheduled`).
    SummarizationRetryScheduled {
        /// 1-indexed retry attempt.
        attempt: u32,
        /// Retry budget.
        max_attempts: u32,
        /// Backoff before the retry, in milliseconds.
        delay_ms: u64,
        /// The error that triggered the retry.
        error_message: String,
    },

    /// A summarization retry attempt began after its backoff (upstream
    /// `summarization_retry_attempt_start`).
    SummarizationRetryAttemptStart {
        /// What is being summarized.
        source: SummarizationRetrySource,
    },

    /// The summarization retry loop ended (upstream
    /// `summarization_retry_finished`).
    SummarizationRetryFinished,

    /// Streamed output of a user `!cmd` / RPC `bash` command (upstream
    /// `bash_execution_update`).
    BashExecutionUpdate {
        /// RPC request id of the `bash` command, when there was one.
        id: Option<String>,
        /// Newly produced (sanitized) output.
        delta: String,
    },

    /// A session entry was appended to the store.
    ///
    /// Emitted for *every* persisted entry, so an external observer can
    /// mirror the transcript without re-reading the file.
    EntryAppended {
        /// The entry that was written.
        entry: SessionEntry,
    },

    /// The session's display name changed.
    ///
    /// `name` is `None` when the name was cleared, which upstream spells
    /// as `name: string | undefined` — the field is present with an
    /// undefined value rather than absent, so a consumer can tell
    /// "renamed to nothing" from "no name field in this event".
    SessionInfoChanged {
        /// The new display name, if any.
        name: Option<String>,
    },

    /// The session's thinking level changed.
    ThinkingLevelChanged {
        /// The level applied to the next provider call.
        level: ThinkingLevel,
    },

    /// Agent surface error (stream / tool / provider). The TUI
    /// surfaces this as a banner and falls back to print mode when the
    /// error indicates the renderer is unusable.
    Error(String),
}

/// What a summarization retry is for (upstream
/// `summarization_retry_attempt_start.source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SummarizationRetrySource {
    /// Summary of an abandoned branch.
    BranchSummary,
    /// A compaction of the given reason.
    Compaction(CompactionReason),
}

/// What triggered a compaction, mirroring upstream's
/// `"manual" | "threshold" | "overflow"` union
/// (`packages/coding-agent/src/core/agent-session.ts:157`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompactionReason {
    /// `/compact`, or the `compact` RPC command.
    Manual,
    /// The context budget for the next turn was reached.
    Threshold,
    /// The provider reported that the request overflowed its window.
    Overflow,
}

/// Bridge from the session layer's reason enum.
///
/// The two enums exist separately on purpose: `pi-protocol`'s is the
/// extension-facing one (`session_compact.reason`), this one is the
/// agent-facing one (`compaction_start.reason`), and each is serialized
/// in its own place. A `From` rather than a type alias keeps a call site
/// from silently reinterpreting one as the other — the variants happen to
/// line up today, and a new one on either side then fails to compile here
/// instead of quietly serializing as something nobody expects.
impl From<pi_protocol::CompactReason> for CompactionReason {
    fn from(reason: pi_protocol::CompactReason) -> Self {
        match reason {
            pi_protocol::CompactReason::Manual => Self::Manual,
            pi_protocol::CompactReason::Threshold => Self::Threshold,
            pi_protocol::CompactReason::Overflow => Self::Overflow,
        }
    }
}

/// One incremental update emitted between `MessageStart` and
/// `MessageEnd`.
///
/// `serde-wasm-bindgen` cannot serialise tagged-enum newtype variants
/// directly (`TextDelta("foo")` becomes a `{ "TextDelta": "foo" }`
/// object in JSON, which the JS host would have to dig into). We
/// therefore use `#[serde(tag = "kind", content = "data")]` so the
/// payload sits in a flat `data` field — matching the TS agent's
/// `MessageUpdate` surface where the payload type is a discriminant
/// (`"text_delta"`, `"thinking_delta"`, `"tool_call_delta"`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AssistantMessageUpdate {
    /// Text delta — append to the current assistant block.
    TextDelta {
        /// New text fragment to append.
        delta: String,
    },
    /// Thinking/reasoning delta — append to a (possibly collapsed)
    /// thinking block.
    ThinkingDelta {
        /// New thinking fragment to append.
        delta: String,
    },
    /// Tool-call delta — index identifies which tool call the delta
    /// belongs to. `id` and `name` are populated on the first delta
    /// for a given index; subsequent deltas carry only `arguments_delta`.
    ToolCallDelta {
        /// Provider-assigned tool call index.
        index: u32,
        /// Provider-issued identifier (first delta only).
        id: Option<String>,
        /// Tool name (first delta only).
        name: Option<String>,
        /// Argument fragment to append to the JSON arguments string.
        arguments_delta: Option<String>,
    },
}
