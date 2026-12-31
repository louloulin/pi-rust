//! Agent + extension event surface.
//!
//! Mirrors the typed event union in `packages/agent/src/types.ts` and the
//! extension event surface in `packages/coding-agent/src/extensions/types.ts`.

use serde::{Deserialize, Serialize};

use crate::{Content, ImageContent, Message, ToolCall, ToolResult, Usage};

/// Final stop reason of an assistant turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// Model emitted text/tool calls and stopped naturally.
    Stop,
    /// Model requested a tool invocation; the loop will execute it.
    /// Upstream spells it `toolUse`; the old `tool_use` is still read.
    #[serde(rename = "toolUse", alias = "tool_use")]
    ToolUse,
    /// Max output tokens hit before a natural stop. Upstream spells it
    /// `length`; the old `max_tokens` is still read.
    #[serde(rename = "length", alias = "max_tokens", alias = "maxTokens")]
    MaxTokens,
    /// Generation aborted by the user.
    Aborted,
    /// Generation failed with an error message.
    Error,
    /// Model finished its turn with an empty content array.
    Empty,
}

/// Per-token event stream emitted during assistant generation.
///
/// This is the Rust analogue of `AssistantMessageEvent` in
/// `packages/ai/src/types.ts`. The `*Delta` variants are what providers
/// emit natively. The `*Start` / `*End` block events and their `partial`
/// snapshots are added to a stream by `pi_ai::stream::with_block_events`
/// (a provider may also emit them itself); consumers that only fold deltas
/// can ignore them. Deltas deliberately carry no `partial`: a snapshot per
/// delta would clone the whole growing message on every token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AssistantMessageEvent {
    /// Generation started.
    Start {
        /// Model identifier.
        model: String,
    },
    /// A text delta arrived.
    TextDelta {
        /// The new text.
        delta: String,
    },
    /// A reasoning/thinking delta arrived.
    ThinkingDelta {
        /// The new thinking text.
        delta: String,
    },
    /// A tool call arrived (possibly partial).
    ToolCallDelta {
        /// Tool call index.
        index: u32,
        /// Provider-issued identifier (when first seen).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// Tool name (when first seen).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Argument fragment.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        arguments_delta: Option<String>,
    },
    /// A text content block opened (upstream `text_start`). The block is
    /// empty here and grows through [`AssistantMessageEvent::TextDelta`].
    TextStart {
        /// Index of the block in the message content.
        #[serde(rename = "contentIndex")]
        content_index: u32,
        /// The response so far (upstream `partial`), when the producer
        /// tracks one. See `pi_ai::stream::with_block_events`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        partial: Option<Box<AssistantMessage>>,
    },
    /// A text content block closed (upstream `text_end`).
    TextEnd {
        /// Index of the block in the message content.
        #[serde(rename = "contentIndex")]
        content_index: u32,
        /// The complete text of the block.
        content: String,
        /// The response so far.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        partial: Option<Box<AssistantMessage>>,
    },
    /// A thinking block opened (upstream `thinking_start`).
    ThinkingStart {
        /// Index of the block in the message content.
        #[serde(rename = "contentIndex")]
        content_index: u32,
        /// The response so far.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        partial: Option<Box<AssistantMessage>>,
    },
    /// A thinking block closed (upstream `thinking_end`).
    ThinkingEnd {
        /// Index of the block in the message content.
        #[serde(rename = "contentIndex")]
        content_index: u32,
        /// The complete thinking text of the block.
        content: String,
        /// The response so far.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        partial: Option<Box<AssistantMessage>>,
    },
    /// A tool-call block opened (upstream `toolcall_start`).
    ToolCallStart {
        /// Index of the block in the message content.
        #[serde(rename = "contentIndex")]
        content_index: u32,
        /// The response so far.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        partial: Option<Box<AssistantMessage>>,
    },
    /// A tool-call block closed (upstream `toolcall_end`).
    ToolCallEnd {
        /// Index of the block in the message content.
        #[serde(rename = "contentIndex")]
        content_index: u32,
        /// The finished call, with its arguments parsed.
        #[serde(rename = "toolCall")]
        tool_call: ToolCall,
        /// The response so far.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        partial: Option<Box<AssistantMessage>>,
    },
    /// Generation finished.
    Done {
        /// Final message content.
        content: Vec<Content>,
        /// Stop reason.
        stop_reason: StopReason,
        /// Token usage.
        usage: Usage,
    },
    /// Generation aborted.
    Aborted,
    /// Generation failed.
    Error {
        /// Provider-specific error message.
        message: String,
    },
}

/// Full assistant message returned at the end of a stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssistantMessage {
    /// Model identifier.
    pub model: String,
    /// Final content blocks.
    pub content: Vec<Content>,
    /// Stop reason.
    pub stop_reason: StopReason,
    /// Token usage.
    pub usage: Usage,
    /// Provider error text, present when [`AssistantMessage::stop_reason`] is
    /// [`StopReason::Error`] or [`StopReason::Aborted`].
    ///
    /// Mirrors upstream `AssistantMessage.errorMessage`
    /// (`packages/ai/src/types.ts`). Overflow / retry classification reads it
    /// before falling back to scanned content text (see
    /// `pi_ai::is_context_overflow`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

/// Lifecycle event delivered to extensions.
///
/// Two families live in this enum:
///
/// * **Rust-native** variants from Stage 3 (`session_start`,
///   `user_message`, `resources_discover`). Their payloads are Rust
///   shapes and do **not** match upstream's field names.
/// * **Upstream-parity** variants (LUM-1246, extended by LUM-1330 for the
///   tool hooks). Tag *and* payload field names mirror
///   `packages/coding-agent/src/core/extensions/types.ts` — a snake_case
///   `type` tag with camelCase fields — so a TypeScript plugin that reads
///   `event.toolCallId` / `event.assistantMessageEvent` works without an
///   adapter. Field names are pinned with explicit `rename`s rather than a
///   container attribute so the parity is visible at the definition site.
///
/// `ExtensionEvent::name()` returns the wire tag; it is the string a plugin
/// passes to `pi.on(...)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ExtensionEvent {
    // ------------------------------------------------------------------
    // Upstream parity — tool hooks (LUM-1330) and the Rust-native extras.
    // ------------------------------------------------------------------
    /// Upstream `session_start`: a session was started, loaded or reloaded.
    SessionStart {
        /// Why this session start happened.
        #[serde(default)]
        reason: SessionStartReason,
        /// Previously active session file. Present for `new`, `resume` and
        /// `fork` when the host knows it.
        #[serde(
            rename = "previousSessionFile",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        previous_session_file: Option<String>,
    },
    /// Agent received a user message (Rust-native; upstream has no
    /// `user_message` — see [`ExtensionEvent::Input`]).
    UserMessage {
        /// The user message.
        message: Message,
    },
    /// Upstream `tool_call`: the agent is about to run a tool, and a
    /// handler may block it, ask the loop to stop after this batch, or
    /// patch the arguments in place.
    ///
    /// Payload parity (LUM-1330): `toolCallId` / `toolName` / `input` are
    /// upstream's field names, so a TypeScript plugin that reads
    /// `event.input` sees the same object it sees under pi-ts. Before
    /// LUM-1330 this variant carried the Rust-native `{ call }` shape,
    /// which no upstream plugin could read.
    ToolCall {
        /// Provider-issued tool call id.
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        /// Registered tool name.
        #[serde(rename = "toolName")]
        tool_name: String,
        /// Parsed tool arguments. A handler mutating `event.input` in
        /// place patches the arguments the executor receives.
        #[serde(rename = "input")]
        input: serde_json::Value,
    },
    /// Upstream `tool_result`: a tool finished, and a handler may replace
    /// the content / `isError` flag / structured details.
    ToolResult {
        /// Provider-issued tool call id.
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        /// Registered tool name.
        #[serde(rename = "toolName")]
        tool_name: String,
        /// Arguments the call ran with (post-`tool_call` patching).
        #[serde(rename = "input")]
        input: serde_json::Value,
        /// Result blocks. Upstream types this as `(TextContent |
        /// ImageContent)[]`; the port reuses [`Content`], which is a
        /// superset — a plugin that reads `item.text` off a text block
        /// works unchanged.
        content: Vec<Content>,
        /// Whether the tool failed.
        #[serde(rename = "isError")]
        is_error: bool,
        /// Structured details, when the tool produced any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<serde_json::Value>,
    },
    /// An extension is asked to advertise extra skill / prompt / theme
    /// paths. Mirrors upstream `resources_discover`.
    ResourcesDiscover {
        /// Working directory the session opened in.
        cwd: String,
        /// Why discovery runs.
        reason: ResourcesDiscoverReason,
    },

    // ------------------------------------------------------------------
    // Upstream parity — session lifecycle.
    // ------------------------------------------------------------------
    /// Upstream `session_shutdown`: fired when the extension runtime is
    /// torn down by quit, reload, or session replacement.
    ///
    /// Stage 3 shipped this as `SessionEnd` (tag `session_end`); the shim
    /// still accepts `session_end` as an alias (see
    /// the `EVENT_ALIASES` table in `prelude.mjs`).
    SessionShutdown {
        /// Why the runtime is going away.
        reason: SessionShutdownReason,
        /// Destination session file, when shutdown is a session swap.
        #[serde(
            rename = "targetSessionFile",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        target_session_file: Option<String>,
    },
    /// Upstream `session_info_changed`: the session's metadata changed.
    SessionInfoChanged {
        /// Current normalized session name; `None` when it was cleared.
        #[serde(rename = "name")]
        name: Option<String>,
    },
    /// Upstream `session_compact`: context compaction succeeded.
    SessionCompact {
        /// What triggered the compaction.
        reason: CompactReason,
        /// Estimated input tokens before the rewrite.
        #[serde(rename = "tokensBefore")]
        tokens_before: u32,
        /// Estimated input tokens after the rewrite.
        #[serde(rename = "tokensAfter")]
        tokens_after: u32,
        /// How many trailing messages were retained verbatim.
        #[serde(rename = "retained")]
        retained: usize,
    },
    /// Upstream `session_before_switch`: a session swap is about to happen.
    /// A handler may return `{ cancel: true }` to stop it.
    SessionBeforeSwitch {
        /// Why the session is being replaced.
        reason: SessionBeforeSwitchReason,
        /// Destination session file, when the swap names one.
        #[serde(
            rename = "targetSessionFile",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        target_session_file: Option<String>,
    },
    /// Upstream `session_before_fork`: a fork is about to happen. A handler
    /// may return `{ cancel: true }` to stop it.
    SessionBeforeFork {
        /// Entry the fork is anchored on.
        #[serde(rename = "entryId")]
        entry_id: String,
        /// Whether the anchor entry itself is included.
        position: ForkPosition,
    },
    /// `session_fork`: a fork was just created. Carries the new
    /// session id and the parent session id so the extension can
    /// match them. Mirrors
    /// `pi_agent_rust`'s `session_before_fork` veto path: the
    /// upstream `session_before_fork` event lets a plugin refuse a
    /// fork; this `SessionFork` event lets it observe the success
    /// path. Subscribed via `pi.on("session_fork", handler)`.
    SessionFork {
        /// New session id created by the fork.
        #[serde(rename = "sessionId")]
        session_id: String,
        /// Parent session id the fork was anchored on.
        #[serde(rename = "parentId")]
        parent_id: String,
        /// Entry the fork was anchored on (same as `entry_id`
        /// upstream emits on `session_before_fork`).
        #[serde(rename = "entryId")]
        entry_id: String,
    },
    /// Upstream `session_before_compact`: context compaction is about to run.
    /// A handler may return `{ cancel: true }` to stop it.
    SessionBeforeCompact {
        /// What triggered the compaction.
        reason: CompactReason,
        /// True when the aborted turn is retried after this compaction.
        #[serde(rename = "willRetry")]
        will_retry: bool,
        /// Extra instructions the user attached to `/compact`.
        #[serde(
            rename = "customInstructions",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        custom_instructions: Option<String>,
    },
    /// Upstream `session_compact_failed`: compaction failed or was aborted.
    SessionCompactFailed {
        /// What triggered the compaction attempt.
        reason: CompactReason,
        /// Error text when it failed for a non-abort reason.
        #[serde(
            rename = "errorMessage",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        error_message: Option<String>,
        /// True when the attempt was cancelled or aborted.
        aborted: bool,
        /// True when the aborted turn would have been retried.
        #[serde(rename = "willRetry")]
        will_retry: bool,
        /// True when the failing compaction content came from an extension.
        #[serde(rename = "fromExtension")]
        from_extension: bool,
    },
    /// Upstream `session_before_tree`: tree navigation is about to happen.
    /// A handler may return `{ cancel: true }` to stop it.
    SessionBeforeTree {
        /// Entry the navigation targets.
        #[serde(rename = "targetId")]
        target_id: String,
        /// Entry that was the leaf before the navigation.
        #[serde(rename = "oldLeafId", default, skip_serializing_if = "Option::is_none")]
        old_leaf_id: Option<String>,
        /// Whether the user asked for a branch summary.
        #[serde(rename = "userWantsSummary")]
        user_wants_summary: bool,
        /// Custom summarization instructions, when any.
        #[serde(
            rename = "customInstructions",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        custom_instructions: Option<String>,
    },
    /// Upstream `session_tree`: navigation in the session tree finished.
    SessionTree {
        /// Leaf the session now points at.
        #[serde(rename = "newLeafId")]
        new_leaf_id: Option<String>,
        /// Leaf the session pointed at before.
        #[serde(rename = "oldLeafId")]
        old_leaf_id: Option<String>,
        /// True when an extension supplied the branch summary.
        #[serde(rename = "fromExtension")]
        from_extension: bool,
    },

    // ------------------------------------------------------------------
    // Upstream parity — agent / turn / message.
    // ------------------------------------------------------------------
    /// Upstream `agent_start`: an agent loop started.
    AgentStart,
    /// Upstream `agent_end`: an agent loop ended.
    AgentEnd {
        /// Message log the run produced.
        messages: Vec<Message>,
    },
    /// Upstream `turn_start`.
    TurnStart {
        /// Zero-based index of this turn inside the session.
        #[serde(rename = "turnIndex")]
        turn_index: usize,
        /// Unix milliseconds when the turn began.
        #[serde(rename = "timestamp")]
        timestamp: i64,
    },
    /// Upstream `turn_end`. A handler may return `{ entries, continue }`
    /// (`BoundaryResult`); `continue: true` guarantees one more request.
    TurnEnd {
        /// Zero-based index of this turn inside the run.
        #[serde(rename = "turnIndex")]
        turn_index: usize,
        /// The assistant message the turn finished with.
        message: Message,
        /// Tool results the turn produced.
        #[serde(rename = "toolResults")]
        tool_results: Vec<Message>,
        /// Entry drafts appended so far (upstream `BoundaryState.entries`).
        #[serde(default)]
        entries: Vec<serde_json::Value>,
        /// Whether a next provider request is already scheduled.
        #[serde(rename = "continue", default)]
        continue_run: bool,
        /// Preview of the context the next request would carry.
        #[serde(default)]
        context: serde_json::Value,
        /// How the turn ended.
        #[serde(default = "default_outcome")]
        outcome: AgentActivityOutcome,
    },
    /// Upstream `message_start`.
    MessageStart {
        /// The message that started streaming.
        message: Message,
    },
    /// Upstream `message_update`.
    MessageUpdate {
        /// The in-progress message (text and thinking folded so far).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<Message>,
        /// The delta, shaped like upstream's `AssistantMessageEvent`.
        #[serde(rename = "assistantMessageEvent")]
        assistant_message_event: serde_json::Value,
    },
    /// Upstream `message_end`.
    MessageEnd {
        /// The finished message.
        message: Message,
    },
    /// Upstream `context`: the message list is about to be handed to the
    /// model. A handler may return `{ messages }` to replace it.
    Context {
        /// Messages the request is about to carry.
        messages: Vec<Message>,
    },
    /// Upstream `before_provider_request`: the request payload is about to be
    /// sent. A handler's return value replaces the payload upstream; the Rust
    /// port has no wire-payload seam yet, so the value is advisory (see
    /// `docs/LUM1432_EXTENSION_EVENTS.md`).
    BeforeProviderRequest {
        /// Request descriptor the port is about to hand to the provider
        /// adapter.
        payload: serde_json::Value,
    },
    /// Upstream `before_provider_headers`: request headers were assembled.
    /// Handlers mutate `headers` in place upstream; the Rust adapters take
    /// only a credential + base URL, so the map is advisory today.
    BeforeProviderHeaders {
        /// Headers the port knows about at this seam.
        headers: serde_json::Map<String, serde_json::Value>,
    },
    /// Upstream `after_provider_response`: a provider response was received.
    AfterProviderResponse {
        /// HTTP status. `0` means the Rust adapters did not surface one
        /// (documented gap); `200` means the stream was established.
        status: u16,
        /// Response headers, empty when the adapters did not surface them.
        headers: serde_json::Map<String, serde_json::Value>,
    },
    /// Upstream `before_agent_start`: a user prompt was submitted, the agent
    /// run has not started yet. A handler may return `{ systemPrompt }` to
    /// replace the system prompt for the run and `{ message }` to inject a
    /// custom message ahead of the prompt.
    BeforeAgentStart {
        /// Always `user` here (the `custom` trigger needs `sendMessage`
        /// with `triggerTurn`, which the port does not route through this
        /// event).
        #[serde(rename = "messageType", default = "default_message_type")]
        message_type: String,
        /// Raw user prompt text.
        prompt: String,
        /// Images attached to the prompt (omitted when there are none).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ExtensionImage>,
        /// Assembled system prompt.
        #[serde(rename = "systemPrompt")]
        system_prompt: String,
        /// Mutable prompt sections (upstream `NormalizedBuildSystemPromptOptions`).
        #[serde(rename = "systemPromptOptions", default)]
        system_prompt_options: serde_json::Value,
    },
    /// Upstream `agent_settled`: the run finished and no retry, compaction or
    /// queued continuation will follow.
    AgentSettled {
        /// Whether the run ended because it was aborted (for example Escape).
        #[serde(default)]
        aborted: bool,
    },
    /// Upstream `agent_before_settle`: the run is about to settle. A handler
    /// may return `{ entries, continue }` to append entries and force one
    /// more provider request.
    AgentBeforeSettle {
        /// Entry drafts appended so far (opaque upstream `SessionBoundaryDraft`s).
        entries: Vec<serde_json::Value>,
        /// Whether a next provider request is already scheduled.
        #[serde(rename = "continue")]
        continue_run: bool,
        /// Preview of the context the next request would carry.
        context: serde_json::Value,
        /// `completed`, `aborted` or `error`.
        outcome: AgentActivityOutcome,
    },
    /// Upstream `mcp_servers_change`: an extension registered or unregistered
    /// an MCP server after the extensions were bound.
    McpServersChange {
        /// Every registered server after the change.
        servers: Vec<serde_json::Value>,
    },
    /// Upstream `context_with_system`: the full transcript, system messages
    /// included, is about to be sent. The handler's `{ messages }` is sent
    /// as returned.
    ContextWithSystem {
        /// Messages the request is about to carry.
        messages: Vec<Message>,
    },

    // ------------------------------------------------------------------
    // Upstream parity — tool execution.
    // ------------------------------------------------------------------
    /// Upstream `tool_execution_start`.
    ToolExecutionStart {
        /// Provider-issued tool call id.
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        /// Tool name.
        #[serde(rename = "toolName")]
        tool_name: String,
        /// Parsed tool arguments.
        #[serde(rename = "args")]
        args: serde_json::Value,
        /// Upstream `parentToolCallId`: the model-issued call that made this one
        /// through `ctx.executeTool()`.
        #[serde(
            rename = "parentToolCallId",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        parent_tool_call_id: Option<String>,
    },
    /// Upstream `tool_execution_update`.
    ToolExecutionUpdate {
        /// Provider-issued tool call id.
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        /// Tool name.
        #[serde(rename = "toolName")]
        tool_name: String,
        /// Parsed tool arguments.
        #[serde(rename = "args")]
        args: serde_json::Value,
        /// Partial output produced so far (Rust emits text, not upstream's
        /// typed `partialResult` object).
        #[serde(rename = "partialResult")]
        partial_result: String,
        /// Upstream `parentToolCallId`: the model-issued call that made this one
        /// through `ctx.executeTool()`.
        #[serde(
            rename = "parentToolCallId",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        parent_tool_call_id: Option<String>,
    },
    /// Upstream `tool_execution_end`.
    ToolExecutionEnd {
        /// Provider-issued tool call id.
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        /// Tool name.
        #[serde(rename = "toolName")]
        tool_name: String,
        /// Final tool result (Rust shape; upstream sends the raw result).
        #[serde(rename = "result")]
        result: ToolResult,
        /// Whether the tool failed.
        #[serde(rename = "isError")]
        is_error: bool,
        /// Milliseconds the tool took to execute.
        #[serde(
            rename = "durationMs",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        duration_ms: Option<u64>,
        /// Upstream `parentToolCallId`: the model-issued call that made this one
        /// through `ctx.executeTool()`.
        #[serde(
            rename = "parentToolCallId",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        parent_tool_call_id: Option<String>,
    },

    // ------------------------------------------------------------------
    // Upstream parity — model / thinking / bash / input.
    // ------------------------------------------------------------------
    /// Upstream `model_select`.
    ModelSelect {
        /// Model id that became active.
        #[serde(rename = "model")]
        model: String,
        /// Model id that was active before, when there was one.
        #[serde(
            rename = "previousModel",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        previous_model: Option<String>,
        /// How the switch happened.
        #[serde(rename = "source")]
        source: ModelSelectSource,
    },
    /// Upstream `thinking_level_select`.
    ThinkingLevelSelect {
        /// Level that became active.
        level: String,
        /// Level that was active before.
        #[serde(rename = "previousLevel")]
        previous_level: String,
    },
    /// Upstream `user_bash`.
    UserBash {
        /// Command line the user typed (without the `!` / `!!` prefix).
        command: String,
        /// True for `!!`, i.e. excluded from the model's context.
        #[serde(rename = "excludeFromContext")]
        exclude_from_context: bool,
        /// Working directory the command runs in.
        cwd: String,
    },
    /// Upstream `input`: user input was received before agent processing.
    Input {
        /// The input text.
        text: String,
        /// Attached images, if any. Upstream types this `images?:`
        /// (`types.ts:868`); omitted rather than sent as `[]` so a
        /// handler doing `"images" in event` sees the same thing it sees
        /// in TS.
        #[serde(rename = "images", skip_serializing_if = "Vec::is_empty", default)]
        images: Vec<ExtensionImage>,
        /// Where the input came from.
        source: InputSource,
        /// How the prompt will be delivered if a turn is already running.
        /// Upstream `streamingBehavior?` (`types.ts:871`): `undefined`
        /// when idle, and the delivery mode otherwise. A handler that
        /// rewrites the text is usually branching on this — "append to
        /// the running turn" and "queue for later" are different
        /// intents, and pi-rust's pending queues make them observably
        /// different.
        #[serde(
            rename = "streamingBehavior",
            skip_serializing_if = "Option::is_none",
            default
        )]
        streaming_behavior: Option<ExtensionStreamingBehavior>,
    },

    // ------------------------------------------------------------------
    // Upstream parity — trust and blocking UI prompts.
    // ------------------------------------------------------------------
    /// Upstream `project_trust`: the project needs a trust decision and a
    /// loaded extension may answer it.
    ProjectTrust {
        /// Working directory whose trust is undecided.
        cwd: String,
    },
    /// Upstream `ui_prompt_start`: Pi started waiting on a blocking
    /// extension UI prompt.
    UiPromptStart {
        /// Which dialog kind is blocking.
        kind: UiPromptKind,
        /// Dialog title, when the caller supplied one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// Upstream `ui_prompt_end`: Pi is no longer waiting on the prompt.
    UiPromptEnd {
        /// Which dialog kind was blocking.
        kind: UiPromptKind,
        /// Dialog title, when the caller supplied one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// Upstream `provider_stream_event`: a parsed provider stream event, before
    /// the port normalizes it.
    ProviderStreamEvent {
        /// Provider id.
        provider: String,
        /// Wire API the stream speaks.
        api: String,
        /// Model id.
        model: String,
        /// The parsed provider event.
        data: serde_json::Value,
    },
    /// Upstream `cache_warming_decision`: the cache warmer asks whether to
    /// send a refresh. A handler may return `{ action }` (`warm` / `stop`).
    CacheWarmingDecision {
        /// Price of this refresh.
        #[serde(rename = "warmCost")]
        warm_cost: f64,
        /// Extra price of the next real request if the cache entry is lost.
        #[serde(rename = "missCost")]
        miss_cost: f64,
        /// Estimated chance a real request arrives before the entry expires.
        #[serde(rename = "continuationProbability")]
        continuation_probability: f64,
        /// The warmer's own decision: `warm` or `stop`.
        action: String,
    },
}

/// Outcome of an agent run as reported to boundary hooks
/// (`agent_before_settle.outcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentActivityOutcome {
    /// The run finished normally.
    Completed,
    /// The run was aborted.
    Aborted,
    /// The run failed.
    Error,
}

fn default_outcome() -> AgentActivityOutcome {
    AgentActivityOutcome::Completed
}

fn default_message_type() -> String {
    "user".to_string()
}

/// Why a session start happened (`session_start.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStartReason {
    /// The process started.
    #[default]
    Startup,
    /// Extensions were reloaded.
    Reload,
    /// A new session replaced the previous one.
    New,
    /// A stored session was resumed.
    Resume,
    /// A session was forked from the previous one.
    Fork,
}

impl ExtensionEvent {
    /// A `session_start` with reason `startup` and no previous session file.
    #[must_use]
    pub fn session_start() -> Self {
        Self::SessionStart {
            reason: SessionStartReason::Startup,
            previous_session_file: None,
        }
    }

    /// A `session_start` with an explicit reason.
    #[must_use]
    pub fn session_start_with(
        reason: SessionStartReason,
        previous_session_file: Option<String>,
    ) -> Self {
        Self::SessionStart {
            reason,
            previous_session_file,
        }
    }

    /// The wire tag of this event — the string a plugin hands to `pi.on`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::SessionStart { .. } => "session_start",
            Self::UserMessage { .. } => "user_message",
            Self::ToolCall { .. } => "tool_call",
            Self::ToolResult { .. } => "tool_result",
            Self::ResourcesDiscover { .. } => "resources_discover",
            Self::SessionShutdown { .. } => "session_shutdown",
            Self::SessionInfoChanged { .. } => "session_info_changed",
            Self::SessionCompact { .. } => "session_compact",
            Self::SessionBeforeSwitch { .. } => "session_before_switch",
            Self::SessionBeforeFork { .. } => "session_before_fork",
            Self::SessionFork { .. } => "session_fork",
            Self::SessionBeforeCompact { .. } => "session_before_compact",
            Self::SessionCompactFailed { .. } => "session_compact_failed",
            Self::SessionBeforeTree { .. } => "session_before_tree",
            Self::SessionTree { .. } => "session_tree",
            Self::AgentStart => "agent_start",
            Self::AgentEnd { .. } => "agent_end",
            Self::TurnStart { .. } => "turn_start",
            Self::TurnEnd { .. } => "turn_end",
            Self::MessageStart { .. } => "message_start",
            Self::MessageUpdate { .. } => "message_update",
            Self::MessageEnd { .. } => "message_end",
            Self::Context { .. } => "context",
            Self::BeforeProviderRequest { .. } => "before_provider_request",
            Self::BeforeProviderHeaders { .. } => "before_provider_headers",
            Self::AfterProviderResponse { .. } => "after_provider_response",
            Self::BeforeAgentStart { .. } => "before_agent_start",
            Self::AgentSettled { .. } => "agent_settled",
            Self::AgentBeforeSettle { .. } => "agent_before_settle",
            Self::McpServersChange { .. } => "mcp_servers_change",
            Self::ContextWithSystem { .. } => "context_with_system",
            Self::ToolExecutionStart { .. } => "tool_execution_start",
            Self::ToolExecutionUpdate { .. } => "tool_execution_update",
            Self::ToolExecutionEnd { .. } => "tool_execution_end",
            Self::ModelSelect { .. } => "model_select",
            Self::ThinkingLevelSelect { .. } => "thinking_level_select",
            Self::UserBash { .. } => "user_bash",
            Self::Input { .. } => "input",
            Self::ProjectTrust { .. } => "project_trust",
            Self::UiPromptStart { .. } => "ui_prompt_start",
            Self::UiPromptEnd { .. } => "ui_prompt_end",
            Self::ProviderStreamEvent { .. } => "provider_stream_event",
            Self::CacheWarmingDecision { .. } => "cache_warming_decision",
        }
    }
    /// Default dispatch budget for an actionable event, in milliseconds.
    ///
    /// Handlers on this tier may block waiting on the user (a tool
    /// confirmation, a trust prompt) or transform a payload, so they need
    /// room without being unbounded.
    pub const EXTENSION_EVENT_TIMEOUT_MS: u64 = 5_000;
    /// Default dispatch budget for an informational event, in milliseconds.
    ///
    /// No production call site reads the response of these events, so a
    /// handler that never returns is pure latency: the old single 5s budget
    /// held the agent for five seconds per fire, invisibly.
    pub const EXTENSION_INFO_EVENT_TIMEOUT_MS: u64 = 500;
    /// Default dispatch budget for `session_before_compact`, in
    /// milliseconds.
    ///
    /// Compaction is the one hookable event whose handler is expected to
    /// itself run a long model call.
    pub const EXTENSION_COMPACT_EVENT_TIMEOUT_MS: u64 = 300_000;

    /// Whether this event's dispatch result is read by any production call
    /// site.
    ///
    /// The split is measured, not guessed from the name. Informational
    /// events are dispatched through `deliver_event` or have their result
    /// discarded (`lifecycle.rs` drops `agent_settled`,
    /// `after_provider_response`, `ui_prompt_start`, `ui_prompt_end`; the
    /// interactive event pump drops the rest). Actionable events have their
    /// result bound and read: `before_provider_headers` feeds request
    /// headers, `tool_call`/`tool_result` can rewrite tools,
    /// `session_before_*` can veto, and `project_trust` returns the trust
    /// decision.
    ///
    /// Two counter-intuitive classifications, both deliberate:
    /// - [`ExtensionEvent::ProjectTrust`] reads like a notification but is
    ///   actionable — its response decides whether the workspace is
    ///   trusted, so a slow interactive prompt must not be truncated to a
    ///   silent "untrusted".
    /// - [`ExtensionEvent::Input`] is classified actionable (upstream
    ///   treats it as hookable and can block or transform input) even
    ///   though pi-rust's only production dispatch site currently discards
    ///   the response. That discard is a recorded defect, not a reason to
    ///   move the budget: if the pump starts honoring responses, the tier
    ///   is already correct.
    ///
    /// The match is exhaustive on purpose: a new variant is a compile error
    /// here until it is classified, so no event can silently inherit a
    /// budget.
    #[must_use]
    pub const fn is_informational(&self) -> bool {
        match self {
            Self::SessionStart { .. }
            | Self::UserMessage { .. }
            | Self::SessionShutdown { .. }
            | Self::SessionInfoChanged { .. }
            | Self::SessionFork { .. }
            | Self::SessionCompact { .. }
            | Self::SessionCompactFailed { .. }
            | Self::SessionTree { .. }
            | Self::AgentStart
            | Self::AgentEnd { .. }
            | Self::AgentSettled { .. }
            | Self::McpServersChange { .. }
            | Self::TurnStart { .. }
            | Self::TurnEnd { .. }
            | Self::MessageStart { .. }
            | Self::MessageUpdate { .. }
            | Self::MessageEnd { .. }
            | Self::ToolExecutionStart { .. }
            | Self::ToolExecutionUpdate { .. }
            | Self::ToolExecutionEnd { .. }
            | Self::ModelSelect { .. }
            | Self::ThinkingLevelSelect { .. }
            | Self::UiPromptStart { .. }
            | Self::UiPromptEnd { .. }
            | Self::AfterProviderResponse { .. }
            | Self::ProviderStreamEvent { .. } => true,
            Self::Input { .. }
            | Self::UserBash { .. }
            | Self::BeforeAgentStart { .. }
            | Self::Context { .. }
            | Self::ContextWithSystem { .. }
            | Self::AgentBeforeSettle { .. }
            | Self::CacheWarmingDecision { .. }
            | Self::BeforeProviderRequest { .. }
            | Self::BeforeProviderHeaders { .. }
            | Self::ToolCall { .. }
            | Self::ToolResult { .. }
            | Self::ProjectTrust { .. }
            | Self::SessionBeforeSwitch { .. }
            | Self::SessionBeforeFork { .. }
            | Self::SessionBeforeCompact { .. }
            | Self::SessionBeforeTree { .. }
            | Self::ResourcesDiscover { .. } => false,
        }
    }

    /// The per-event dispatch budget this event gets when the embedder did
    /// not pin one with an explicit timeout.
    #[must_use]
    pub const fn default_timeout_ms(&self) -> u64 {
        if matches!(self, Self::SessionBeforeCompact { .. }) {
            Self::EXTENSION_COMPACT_EVENT_TIMEOUT_MS
        } else if self.is_informational() {
            Self::EXTENSION_INFO_EVENT_TIMEOUT_MS
        } else {
            Self::EXTENSION_EVENT_TIMEOUT_MS
        }
    }
}

/// Why a session is being replaced (`session_before_switch.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionBeforeSwitchReason {
    /// A brand-new session is starting.
    New,
    /// A stored session is being resumed.
    Resume,
}

/// Where a fork is anchored (`session_before_fork.position`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForkPosition {
    /// Fork before the anchor entry (the entry is not carried over).
    Before,
    /// Fork at the anchor entry (it is the new tip).
    At,
}

/// Which blocking extension UI prompt is in flight
/// (`ui_prompt_start.kind` / `ui_prompt_end.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiPromptKind {
    /// Single-select dialog.
    Select,
    /// Yes/no confirmation.
    Confirm,
    /// Free-form text input.
    Input,
    /// External editor.
    Editor,
    /// Extension-provided custom component.
    Custom,
}

/// Why the extension runtime was torn down (`session_shutdown.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionShutdownReason {
    /// The process is quitting.
    Quit,
    /// Configuration / extensions are being reloaded.
    Reload,
    /// A new session started.
    New,
    /// Another session was resumed.
    Resume,
    /// Another session was forked from this one.
    Fork,
}

/// What triggered a context compaction (`session_compact.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactReason {
    /// The user ran `/compact`.
    Manual,
    /// The context threshold was crossed.
    Threshold,
    /// Recovering from a context overflow error.
    Overflow,
}

/// How a model switch happened (`model_select.source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelSelectSource {
    /// The model was set explicitly (`/model`, `--model`).
    Set,
    /// The user cycled models with a keybinding.
    Cycle,
    /// A stored session restored its model.
    Restore,
}

/// Where user input came from (`input.source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputSource {
    /// The interactive TUI.
    Interactive,
    /// A JSON-RPC client.
    Rpc,
    /// Another extension.
    Extension,
}

/// An image on the `input` event's `images` list, in upstream's wire shape.
///
/// A separate type from [`ImageContent`] for one reason: upstream's
/// `ImageContent` (`packages/ai/src/types.ts:367`) carries a discriminant
/// `type: "image"`, and the only place pi-rust gets that for free is
/// [`Content`]'s `#[serde(tag = "type")]`. `input.images` is a bare list, so
/// serialising [`ImageContent`] directly would emit `{data, mimeType}` with
/// no `type` — a payload a TypeScript handler can still destructure, but not
/// one it can discriminate. The `tool_result` payload gets it right by using
/// `Vec<Content>`; this field is image-only and stays that way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionImage {
    /// Always `"image"`; accepted (and defaulted) on the way in so a
    /// handler that echoes a block back is not rejected for omitting it.
    #[serde(rename = "type", default = "image_tag")]
    kind: String,
    /// Base64-encoded image bytes.
    pub data: String,
    /// MIME type (e.g. `image/png`).
    #[serde(rename = "mimeType", alias = "mime_type")]
    pub mime_type: String,
}

fn image_tag() -> String {
    "image".to_string()
}

impl From<&ImageContent> for ExtensionImage {
    fn from(image: &ImageContent) -> Self {
        Self {
            kind: image_tag(),
            data: image.data.clone(),
            mime_type: image.mime_type.clone(),
        }
    }
}

impl From<ImageContent> for ExtensionImage {
    fn from(image: ImageContent) -> Self {
        Self::from(&image)
    }
}

impl From<ExtensionImage> for ImageContent {
    fn from(image: ExtensionImage) -> Self {
        Self {
            mime_type: image.mime_type,
            data: image.data,
        }
    }
}

/// How a prompt will be delivered while a turn is already running
/// (`input.streamingBehavior`).
///
/// Deliberately *not* the same type as the host's
/// `ExtensionDeliverAs` (in `pi-extensions`): that one is the wire value
/// of `pi.sendUserMessage`'s `deliverAs` and lives downstream of this
/// crate. The two vocabularies happen to be the same two words because
/// upstream uses them for the same decision, but the wire values are
/// spelled differently (`"followUp"` here, and there), and merging them
/// would put a JS-facing spelling in the protocol type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExtensionStreamingBehavior {
    /// Join the turn already running.
    #[serde(rename = "steer")]
    Steer,
    /// Wait for the running turn to end.
    #[serde(rename = "followUp")]
    FollowUp,
}

/// Why an extension is asked to advertise extra resource paths.
///
/// Mirrors the `reason` field of upstream's `ResourcesDiscoverEvent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourcesDiscoverReason {
    /// The session is starting.
    Startup,
    /// Resources are being re-read after a config change.
    Reload,
}

/// UI request delivered to extensions (notify, confirm, input, select, custom).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiRequest {
    /// Non-blocking notification.
    Notify {
        /// Message body.
        message: String,
        /// Severity.
        #[serde(default)]
        level: UiLevel,
    },
    /// Yes/no confirmation.
    Confirm {
        /// Title of the dialog.
        title: String,
        /// Body text.
        body: String,
    },
    /// Free-form text input.
    Input {
        /// Title of the dialog.
        title: String,
        /// Placeholder text.
        #[serde(default)]
        placeholder: Option<String>,
    },
    /// Single-select from a list.
    Select {
        /// Title of the dialog.
        title: String,
        /// Options to choose from.
        options: Vec<String>,
    },
}

/// UI severity — drives colour and icon in the TUI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiLevel {
    /// Informational.
    #[default]
    Info,
    /// Success.
    Success,
    /// Warning.
    Warning,
    /// Error.
    Error,
}

/// Response to a [`UiRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiResponse {
    /// Notify acknowledgment (no payload).
    NotifyAck,
    /// Confirm answer.
    Confirm {
        /// Whether the user accepted.
        accepted: bool,
    },
    /// Input answer.
    Input {
        /// Text the user entered.
        value: String,
    },
    /// Select answer.
    Select {
        /// Selected option (matches one of `UiRequest::Select::options`).
        value: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each new event variant added to the `ExtensionEvent` union must
    /// (a) round-trip through serde with its wire tag, and (b) report
    /// the same tag from `name()`. Pinned so a rename in either place
    /// fails the contract test instead of silently drifting.
    #[test]
    fn provider_stream_event_round_trips() {
        let event = ExtensionEvent::ProviderStreamEvent {
            provider: "anthropic".into(),
            api: "anthropic-messages".into(),
            model: "claude".into(),
            data: serde_json::json!({"chunk": "abc"}),
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "provider_stream_event");
        assert_eq!(json["provider"], "anthropic");
        assert_eq!(event.name(), "provider_stream_event");
        let back: ExtensionEvent = serde_json::from_value(json).unwrap();
        assert_eq!(back, event);
    }

    #[test]
    fn cache_warming_decision_round_trips() {
        let event = ExtensionEvent::CacheWarmingDecision {
            warm_cost: 0.5,
            miss_cost: 4.0,
            continuation_probability: 0.75,
            action: "warm".into(),
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "cache_warming_decision");
        assert_eq!(json["warmCost"], 0.5);
        assert_eq!(json["continuationProbability"], 0.75);
        assert_eq!(event.name(), "cache_warming_decision");
        let back: ExtensionEvent = serde_json::from_value(json).unwrap();
        assert_eq!(back, event);
    }

    #[test]
    fn new_upstream_events_have_their_wire_tags() {
        let settled = ExtensionEvent::AgentSettled { aborted: true };
        let json = serde_json::to_value(&settled).unwrap();
        assert_eq!(json["type"], "agent_settled");
        assert_eq!(json["aborted"], true);

        let before_settle = ExtensionEvent::AgentBeforeSettle {
            entries: vec![],
            continue_run: false,
            context: serde_json::json!({}),
            outcome: AgentActivityOutcome::Completed,
        };
        let json = serde_json::to_value(&before_settle).unwrap();
        assert_eq!(json["type"], "agent_before_settle");
        assert_eq!(json["continue"], false);
        assert_eq!(json["outcome"], "completed");

        let mcp = ExtensionEvent::McpServersChange { servers: vec![] };
        assert_eq!(mcp.name(), "mcp_servers_change");
        let ctx = ExtensionEvent::ContextWithSystem { messages: vec![] };
        assert_eq!(ctx.name(), "context_with_system");
        assert!(!ctx.is_informational());
    }
}
