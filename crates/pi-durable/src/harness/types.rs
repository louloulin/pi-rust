//! Public vocabulary of the harness layer. Port of `harness/types.ts` (the executable task types of
//! `types.ts` lines 136-271 live in [`super::task`] and [`super::runtime`]).

use std::any::Any;
use std::sync::Arc;

use futures::future::BoxFuture;
use pi_chord::context::Context;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::messages::zero_usage;
use super::models::Models;
use super::task::Task;
use crate::error::{Error, Result};
use crate::ids::{ConversationId, EntryId, SubmissionId, TaskId};
use crate::session::Session;
use crate::session::Tx;
use crate::types::{
    ConversationRecord, EntryDraft, EntryRecord, JsonObject, SubmissionRecord, TaskRecord,
};

/// Provider and model ID resolved through the model layer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRef {
    /// Provider id.
    pub provider: String,
    /// Model id.
    pub model_id: String,
}

impl ModelRef {
    /// A reference.
    pub fn new(provider: impl Into<String>, model_id: impl Into<String>) -> Self {
        ModelRef {
            provider: provider.into(),
            model_id: model_id.into(),
        }
    }
}

/// User message content: a string, or a list of text and image blocks.
pub type UserInput = Value;

/// The entry an input is placed as, instead of `pi.user`: an application kind, and data the transcript shows, such as
/// its author. Its model message is still the input's user message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InputEntry {
    /// Application kind; must not start with `pi.`.
    pub kind: String,
    /// Data the transcript shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// How a busy conversation treats an input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhenBusy {
    /// Place at the next tool boundary.
    Steer,
    /// Place after the run ends.
    FollowUp,
    /// Reject with `ConversationBusy`.
    Reject,
}

/// Host submission of user input that may start a run.
#[derive(Clone, Debug, Default)]
pub struct InputSubmissionDraft {
    /// Deduplication key, scoped to the conversation.
    pub request_id: Option<String>,
    /// The user message content.
    pub content: UserInput,
    /// Busy behavior; default follow-up.
    pub when_busy: Option<WhenBusy>,
    /// Place the input as this entry; default `pi.user` without data.
    pub entry: Option<InputEntry>,
}

/// Host submission of a passive entry write.
#[derive(Clone, Debug)]
pub struct WriteSubmissionDraft {
    /// Deduplication key, scoped to the conversation.
    pub request_id: Option<String>,
    /// The entry to write.
    pub entry: EntryDraft,
}

/// Host submission: user input that may start a run, or a passive entry write.
#[derive(Clone, Debug)]
pub enum SubmissionDraft {
    /// User input.
    Input(InputSubmissionDraft),
    /// Passive entry write.
    Write(WriteSubmissionDraft),
}

impl SubmissionDraft {
    /// An input of string content.
    pub fn input(content: impl Into<String>) -> Self {
        SubmissionDraft::Input(InputSubmissionDraft {
            content: Value::String(content.into()),
            ..Default::default()
        })
    }

    /// A write of `entry`.
    pub fn write(entry: EntryDraft) -> Self {
        SubmissionDraft::Write(WriteSubmissionDraft {
            request_id: None,
            entry,
        })
    }

    /// Set the deduplication key.
    pub fn with_request_id(mut self, id: impl Into<String>) -> Self {
        match &mut self {
            SubmissionDraft::Input(draft) => draft.request_id = Some(id.into()),
            SubmissionDraft::Write(draft) => draft.request_id = Some(id.into()),
        }
        self
    }

    /// Set the busy behavior of an input.
    pub fn with_when_busy(mut self, when_busy: WhenBusy) -> Self {
        if let SubmissionDraft::Input(draft) = &mut self {
            draft.when_busy = Some(when_busy);
        }
        self
    }

    /// Place an input as `entry`.
    pub fn with_entry(mut self, entry: InputEntry) -> Self {
        if let SubmissionDraft::Input(draft) = &mut self {
            draft.entry = Some(entry);
        }
        self
    }
}

/// A submission that reached `done` or `unanswered`.
pub type SettledSubmissionRecord = SubmissionRecord;

/// A task that reached `terminal`.
pub type SettledTask = TaskRecord;

/// Options of `Conversation::abort`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ConversationAbortOptions {
    /// Cross background boundaries: mark every live task reached ignoring the background flag, withdraw the queued
    /// inputs of every conversation reached, and wait until those tasks are terminal.
    pub background: bool,
}

/// Post-tools controls requested by a tool result.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolControl {
    /// Tools to offer from the next request on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_tools: Vec<String>,
    /// End the run after this round when every call asks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminate: bool,
    /// End the run and start a new context carrying this text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<String>,
}

/// Remark about a call for the model and the UI, such as truncation or a spill path.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolDiagnostic {
    /// `info`, `warn` or `error`.
    pub severity: String,
    /// Text.
    pub message: String,
    /// Machine-readable code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

impl ToolDiagnostic {
    /// An error diagnostic with a code.
    pub fn error(code: &str, message: impl Into<String>) -> Self {
        ToolDiagnostic {
            severity: "error".into(),
            message: message.into(),
            code: Some(code.into()),
        }
    }
}

/// What a tool returns, on three channels: `output` for the model, `structured_output` for programs that call the
/// tool, and `details` for UIs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolExecutionResult {
    /// For the model: text and image blocks. Omitted: the retained `output()` text.
    pub output: Option<Vec<Value>>,
    /// For programs.
    pub structured_output: Option<Value>,
    /// The call failed (the task still completes).
    pub is_error: Option<bool>,
    /// For UIs. Omitted: the last `details()` value.
    pub details: Option<Value>,
    /// Added after those recorded through `diagnostic()`.
    pub diagnostics: Option<Vec<ToolDiagnostic>>,
    /// Spend of the execution itself, pi-ai `Usage` JSON.
    pub usage: Option<Value>,
    /// Post-tools control.
    pub control: Option<ToolControl>,
}

impl ToolExecutionResult {
    /// A result with one text block.
    pub fn text(text: impl Into<String>) -> Self {
        ToolExecutionResult {
            output: Some(vec![
                serde_json::json!({"type": "text", "text": text.into()}),
            ]),
            ..Default::default()
        }
    }
}

/// Result of a nested call, as `execute_tool()` returns it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NestedToolExecutionResult {
    /// The nested call's tool task.
    pub task_id: TaskId,
    /// The tool's value for programs; a stored `null` stays `Some(Null)`.
    #[serde(
        default,
        deserialize_with = "crate::serde_util::present_value::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    pub structured_output: Option<Value>,
    /// Whether the call failed.
    pub is_error: bool,
    /// Details.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    /// Diagnostics.
    pub diagnostics: Vec<ToolDiagnostic>,
    /// Spend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    /// Execution time of the attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// Whether the tools of one round run at once or one after another in call order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolExecutionMode {
    /// All at once.
    Parallel,
    /// One after another.
    Sequential,
}

/// How many queued items of one mode a boundary places.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueueMode {
    /// All of them.
    #[serde(rename = "all")]
    All,
    /// The first.
    #[serde(rename = "one-at-a-time")]
    OneAtATime,
}

/// Stored choices of one conversation; names, not objects. Unset fields follow the host.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentState {
    /// Model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    /// Thinking level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// An array selects exactly these extensions; an object edits the host default selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<NameSelection>,
    /// Filters the selected extensions' tools: an array enables exactly these; `{remove}` drops names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<NameSelection>,
    /// Filters the enabled tools the model may call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_tools: Option<NameSelection>,
    /// Rendered after every extension section, as the section `instructions`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Directory within the environment's file system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// A stored list of names, or an edit of a default list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum NameSelection {
    /// Exactly these names, in order.
    List(Vec<String>),
    /// Add and remove names.
    Edit {
        /// Names to add.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        add: Option<Vec<String>>,
        /// Names to remove.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remove: Option<Vec<String>>,
    },
}

/// One field of an [`AgentChange`]: unchanged, cleared, or replaced.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Change<T> {
    /// Change nothing.
    #[default]
    Keep,
    /// Clear the stored field.
    Clear,
    /// Replace the stored field.
    Set(T),
}

/// Extensions or tools named in a change: a list, or an edit of the default.
#[derive(Clone, Debug, PartialEq)]
pub enum NamesChange {
    /// Exactly these names.
    List(Vec<String>),
    /// Add and remove.
    Edit {
        /// Names to add.
        add: Option<Vec<String>>,
        /// Names to remove.
        remove: Option<Vec<String>>,
    },
}

/// A change to `pi.agent`: a given field replaces the stored one, `Clear` clears it, `Keep` changes nothing.
#[derive(Clone, Debug, Default)]
pub struct AgentChange {
    /// Model.
    pub model: Change<ModelRef>,
    /// Thinking level.
    pub thinking_level: Change<String>,
    /// Extension selection, by name.
    pub extensions: Change<NamesChange>,
    /// Tool filter, by name.
    pub tools: Change<NamesChange>,
    /// Model tool filter, by name.
    pub model_tools: Change<NamesChange>,
    /// Instructions.
    pub instructions: Change<String>,
    /// Working directory.
    pub cwd: Change<String>,
}

/// A conversation's agent resolved against a registry snapshot and the settings.
#[derive(Clone)]
pub struct Agent {
    /// Model.
    pub model: Option<ModelRef>,
    /// Thinking level (`off` by default).
    pub thinking_level: String,
    /// Selected extensions, in order.
    pub extensions: Vec<Arc<Extension>>,
    /// The tools a request offers, in order.
    pub tools: Vec<ToolRegistration>,
    /// The tools nested calls resolve among, in order.
    pub callable: Vec<ToolRegistration>,
    /// Enabled deferred tools the model may call and is not offered yet.
    pub deferred: Vec<ToolRegistration>,
    /// Extension sections, then `instructions` when set.
    pub sections: Vec<PromptSection>,
    /// Instructions.
    pub instructions: Option<String>,
    /// Working directory.
    pub cwd: Option<String>,
}

/// Replay policy of a tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Replay {
    /// An interrupted execution may rerun.
    Safe,
    /// It never reruns.
    Unsafe,
}

/// Who may call a tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller {
    /// The model.
    Model,
    /// Other tools through `execute_tool()`.
    Tools,
}

/// Output retention of a tool.
#[derive(Clone, Copy, Debug, Default)]
pub struct ToolOutputLimits {
    /// Most bytes.
    pub max_bytes: Option<usize>,
    /// Most lines.
    pub max_lines: Option<usize>,
    /// Keep the head or the tail.
    pub retain: Option<super::output::Retain>,
}

/// Executes a tool call.
pub type ToolExecuteFn = Arc<
    dyn Fn(
            JsonObject,
            super::tool::ToolExecutionApi,
            Context,
        ) -> BoxFuture<'static, Result<ToolExecutionResult>>
        + Send
        + Sync,
>;

/// Repairs arguments before validation.
pub type PrepareArgumentsFn =
    Arc<dyn Fn(&Value) -> std::result::Result<Value, String> + Send + Sync>;

/// Executable tool registered in a registry. Only `name`, `description` and `parameters` enter the transcript.
#[derive(Clone)]
pub struct ToolRegistration {
    /// Tool name.
    pub name: String,
    /// Description for the model.
    pub description: String,
    /// JSON Schema of the arguments object.
    pub parameters: Value,
    /// Whether an interrupted execution may rerun on recovery. Default unsafe.
    pub replay: Option<Replay>,
    /// Default: the settings' `toolExecution`.
    pub execution_mode: Option<ToolExecutionMode>,
    /// Repair arguments models commonly get wrong before validation.
    pub prepare_arguments: Option<PrepareArgumentsFn>,
    /// Schema of `structured_output`.
    pub structured_output_schema: Option<Value>,
    /// Who may call the tool; absent: both.
    pub callers: Option<Vec<Caller>>,
    /// Not offered to the model until loaded.
    pub deferred: bool,
    /// Output retention.
    pub output_limits: Option<ToolOutputLimits>,
    /// The implementation.
    pub execute: ToolExecuteFn,
}

impl ToolRegistration {
    /// A tool with an object schema without properties.
    pub fn new<F, Fut>(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
        execute: F,
    ) -> Self
    where
        F: Fn(JsonObject, super::tool::ToolExecutionApi, Context) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<ToolExecutionResult>> + Send + 'static,
    {
        ToolRegistration {
            name: name.into(),
            description: description.into(),
            parameters,
            replay: None,
            execution_mode: None,
            prepare_arguments: None,
            structured_output_schema: None,
            callers: None,
            deferred: false,
            output_limits: None,
            execute: Arc::new(move |args, api, ctx| Box::pin(execute(args, api, ctx))),
        }
    }

    /// Whether `caller` may call the tool.
    pub fn callable_by(&self, caller: Caller) -> bool {
        self.callers
            .as_ref()
            .is_none_or(|callers| callers.contains(&caller))
    }

    /// The tool as the transcript declares it (`toToolDeclaration`).
    pub fn declaration(&self) -> Value {
        serde_json::json!({"name": self.name, "description": self.description, "parameters": self.parameters})
    }
}

/// Environment of a conversation (file system, shell). The environment layer is not ported; this is the marker the
/// `env` option and prompt sections carry.
pub trait ExecutionEnv: Any + Send + Sync {
    /// For downcasting to the concrete environment.
    fn as_any(&self) -> &dyn Any;
}

/// What `HarnessOptions::env` builds an environment for.
#[derive(Clone)]
pub struct EnvTarget {
    /// The conversation.
    pub conversation_id: ConversationId,
    /// The conversation's agent `cwd`.
    pub cwd: Option<String>,
    /// Committed document reads.
    pub read: Session,
}

/// Builds a conversation's environment at each use.
pub type EnvFn = Arc<
    dyn Fn(EnvTarget, Context) -> BoxFuture<'static, Result<Option<Arc<dyn ExecutionEnv>>>>
        + Send
        + Sync,
>;

/// Input to system prompt section rendering for one request preparation.
#[derive(Clone)]
pub struct PromptInput {
    /// The conversation.
    pub conversation_id: ConversationId,
    /// The request's resolution; `agent.tools` are the tools offered in this request.
    pub agent: Agent,
    /// Built by `HarnessOptions::env` for this preparation.
    pub env: Option<Arc<dyn ExecutionEnv>>,
    /// Sections already in effect after replaying the active transcript.
    pub shown: super::messages::Sections,
    /// Committed document reads.
    pub read: Session,
}

/// Renders a section.
pub type RenderFn =
    Arc<dyn Fn(PromptInput, Context) -> BoxFuture<'static, Result<Option<String>>> + Send + Sync>;

/// One system prompt section; the agent's sections render in order before each request.
#[derive(Clone)]
pub struct PromptSection {
    /// Section key.
    pub key: String,
    /// Renders the section's text, or `None` to omit it.
    pub render: RenderFn,
    /// Default true: wrap the text as `<key>\n...\n</key>`.
    pub tag: Option<bool>,
}

/// Hook handlers a registration carries: the built-in tasks' hooks, or any value a custom task downcasts.
#[derive(Clone)]
pub enum HookHandlers {
    /// Hooks of `pi.generation`.
    Generation(Arc<dyn GenerationHooks>),
    /// Hooks of `pi.tool`.
    Tool(Arc<dyn ToolHooks>),
    /// Hooks of `pi.compaction`.
    Compaction(Arc<dyn CompactionHooks>),
    /// Hooks of a custom task.
    Custom(Arc<dyn Any + Send + Sync>),
}

/// Built by `hook()`; matches tasks by name.
#[derive(Clone)]
pub struct HookRegistration {
    /// Task name.
    pub task: String,
    /// Handlers.
    pub handlers: HookHandlers,
}

/// Wraps a tool; `Err` drops the target and is reported.
pub type ToolWrapFn =
    Arc<dyn Fn(&ToolRegistration) -> std::result::Result<ToolRegistration, String> + Send + Sync>;
/// Wraps a section.
pub type SectionWrapFn =
    Arc<dyn Fn(&PromptSection) -> std::result::Result<PromptSection, String> + Send + Sync>;

/// Built by `wrap_tool()` and `wrap_section()`; targets a tool name or a section key. Wrappers are pure.
#[derive(Clone)]
pub enum Wrap {
    /// Wrap a tool.
    Tool {
        /// Tool name.
        tool: String,
        /// The wrapper.
        wrap: ToolWrapFn,
    },
    /// Wrap a section.
    Section {
        /// Section key.
        section: String,
        /// The wrapper.
        wrap: SectionWrapFn,
    },
}

/// Named bundle of code; installed in a registry and selected by conversations by name.
#[derive(Clone, Default)]
pub struct Extension {
    /// Unique name.
    pub name: String,
    /// Tools.
    pub tools: Vec<ToolRegistration>,
    /// Prompt sections.
    pub sections: Vec<PromptSection>,
    /// Hook registrations.
    pub hooks: Vec<HookRegistration>,
    /// Wrappers applied where this extension is selected, in order.
    pub wraps: Vec<Wrap>,
    /// Resolved by name for every task, whichever conversations select this extension.
    pub tasks: Vec<Task>,
}

impl std::fmt::Debug for Extension {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Extension")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Extension {
    /// An empty extension.
    pub fn new(name: impl Into<String>) -> Self {
        Extension {
            name: name.into(),
            ..Default::default()
        }
    }
}

/// Stored form of the policies below.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationRetryPolicy {
    /// Retry transient failures.
    pub enabled: bool,
    /// Most retries.
    pub max_retries: u32,
    /// Base delay.
    pub base_delay_ms: u64,
    /// Cap of one delay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_agent_delay_ms: Option<u64>,
}

/// Automatic compaction thresholds; manual compaction ignores `enabled`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionPolicy {
    /// Threshold and overflow compaction.
    pub enabled: bool,
    /// Room kept free for the answer.
    pub reserve_tokens: u64,
    /// Approximate size of the recent context a summary keeps verbatim.
    pub keep_recent_tokens: u64,
    /// Background compaction starts this far below the blocking threshold; 0 disables it.
    pub background_tokens: u64,
}

/// How often running progress is committed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressPolicy {
    /// Minimum pause between commits of the answer being generated.
    pub partial_interval_ms: u64,
    /// Minimum pause between commits of running tool output.
    pub output_interval_ms: u64,
}

/// Why a compaction runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompactionReason {
    /// `compact()`.
    Manual,
    /// A threshold in generation preparation.
    Threshold,
    /// A context overflow.
    Overflow,
}

/// Result of a compaction task.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionResult {
    /// Entry of a blocking compaction's summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<EntryId>,
    /// Submission of a conversation-owned compaction's summary write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_id: Option<SubmissionId>,
}

/// Partial run policy: unset fields use the built-in defaults.
#[derive(Clone, Debug, Default)]
pub struct HarnessSettings {
    /// Default extension selection; absent: every installed extension, in install order.
    pub extensions: Option<Vec<Arc<Extension>>>,
    /// Curated request options.
    pub stream: Option<JsonObject>,
    /// Retry policy fields.
    pub retry: PartialRetryPolicy,
    /// Compaction policy fields.
    pub compaction: PartialCompactionPolicy,
    /// Progress policy fields.
    pub progress: PartialProgressPolicy,
    /// Tool execution mode.
    pub tool_execution: Option<ToolExecutionMode>,
    /// Steering queue mode.
    pub steering_mode: Option<QueueMode>,
    /// Follow-up queue mode.
    pub follow_up_mode: Option<QueueMode>,
    /// How long an idle conversation keeps its last context read in memory.
    pub context_retention_ms: Option<u64>,
    /// How long an unobserved loaded document stays in memory (`f64::INFINITY` keeps them).
    pub document_retention_ms: Option<f64>,
}

/// Partial [`ConversationRetryPolicy`].
#[derive(Clone, Debug, Default)]
pub struct PartialRetryPolicy {
    /// `enabled`.
    pub enabled: Option<bool>,
    /// `maxRetries`.
    pub max_retries: Option<u32>,
    /// `baseDelayMs`.
    pub base_delay_ms: Option<u64>,
    /// `maxAgentDelayMs`.
    pub max_agent_delay_ms: Option<u64>,
}

/// Partial [`CompactionPolicy`].
#[derive(Clone, Debug, Default)]
pub struct PartialCompactionPolicy {
    /// `enabled`.
    pub enabled: Option<bool>,
    /// `reserveTokens`.
    pub reserve_tokens: Option<u64>,
    /// `keepRecentTokens`.
    pub keep_recent_tokens: Option<u64>,
    /// `backgroundTokens`.
    pub background_tokens: Option<u64>,
}

/// Partial [`ProgressPolicy`].
#[derive(Clone, Debug, Default)]
pub struct PartialProgressPolicy {
    /// `partialIntervalMs`.
    pub partial_interval_ms: Option<u64>,
    /// `outputIntervalMs`.
    pub output_interval_ms: Option<u64>,
}

/// Resolved settings: every field over its built-in default, object fields merged.
#[derive(Clone, Debug)]
pub struct Settings {
    /// Absent: every installed extension, in install order.
    pub extensions: Option<Vec<Arc<Extension>>>,
    /// Curated request options.
    pub stream: JsonObject,
    /// Retry policy.
    pub retry: ConversationRetryPolicy,
    /// Compaction policy.
    pub compaction: CompactionPolicy,
    /// Progress policy.
    pub progress: ProgressPolicy,
    /// Tool execution mode.
    pub tool_execution: ToolExecutionMode,
    /// Steering queue mode.
    pub steering_mode: QueueMode,
    /// Follow-up queue mode.
    pub follow_up_mode: QueueMode,
    /// Idle context retention.
    pub context_retention_ms: u64,
    /// Document retention.
    pub document_retention_ms: f64,
}

/// Reads the host settings at each access.
pub type SettingsFn = Arc<dyn Fn() -> HarnessSettings + Send + Sync>;

/// Options of `Harness::open`.
#[derive(Clone)]
pub struct HarnessOptions {
    /// Model access used by generation.
    pub models: Models,
    /// The registry read by the scheduler.
    pub registry: super::registry::Registry,
    /// Host settings, read at every resolution.
    pub settings: Option<SettingsFn>,
    /// Builds a conversation's environment at each use.
    pub env: Option<EnvFn>,
    /// Runs in every commit that creates or forks a conversation, after the built-in `pi.*` documents.
    pub conversation_created: Option<ConversationCreatedFn>,
    /// The clock, in milliseconds.
    pub now: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
    /// Receives failures that do not fail the calling operation, and the error that fails the Session, once.
    pub on_report: Option<Arc<dyn Fn(&Error) + Send + Sync>>,
}

impl HarnessOptions {
    /// Options with only the required fields.
    pub fn new(models: Models, registry: super::registry::Registry) -> Self {
        HarnessOptions {
            models,
            registry,
            settings: None,
            env: None,
            conversation_created: None,
            now: None,
            on_report: None,
        }
    }
}

/// Hook run inside a conversation-creating commit.
pub type ConversationCreatedFn =
    Arc<dyn Fn(Tx, ConversationRecord) -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// Runs inside the creating commit, after the creation hook and the `agent` change.
pub type ConversationInit =
    Box<dyn FnOnce(Tx, ConversationId) -> BoxFuture<'static, Result<()>> + Send>;

/// Options of conversation creation and forking.
pub struct ConversationCreateOptions {
    /// Ownership of the new conversation.
    pub ownership: crate::types::ConversationOwnership,
    /// Applied in the creating commit after the creation hook's copy, before `init`.
    pub agent: Option<AgentChange>,
    /// Runs last in the creating commit.
    pub init: Option<ConversationInit>,
}

impl ConversationCreateOptions {
    /// Options with only the ownership.
    pub fn new(ownership: crate::types::ConversationOwnership) -> Self {
        ConversationCreateOptions {
            ownership,
            agent: None,
            init: None,
        }
    }
}

/// Live task and what the scheduler would do with it under the current registry.
#[derive(Clone, Debug)]
pub struct TaskInspection {
    /// The committed record.
    pub record: TaskRecord,
    /// Derived scheduling state.
    pub state: TaskInspectionState,
}

/// Derived scheduling state of a live task.
#[derive(Clone, Debug, PartialEq)]
pub enum TaskInspectionState {
    /// An invocation is active.
    Running,
    /// The next scheduling pass reserves it; `migrates` when its definition is newer and has `migrate`.
    Ready {
        /// A migration runs first.
        migrates: bool,
    },
    /// Waits for these live tasks.
    Waiting {
        /// What it waits for.
        on: Vec<TaskId>,
    },
    /// Outcome held until its ordinary owned work drains.
    Completing,
    /// No registered definition can take it.
    Blocked {
        /// Why.
        reason: BlockedReason,
        /// The migration error, when it failed.
        error: Option<String>,
    },
}

/// Why a pending task cannot be reserved under a registry snapshot. Derived, never persisted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockedReason {
    /// No definition of its kind.
    MissingTask,
    /// The registered definition is older than the record.
    TaskTooOld,
    /// The migration failed or does not exist.
    MigrationFailed,
}

impl BlockedReason {
    /// The persisted spelling used in `orphaned` outcomes.
    pub fn as_str(self) -> &'static str {
        match self {
            BlockedReason::MissingTask => "missing_task",
            BlockedReason::TaskTooOld => "task_too_old",
            BlockedReason::MigrationFailed => "migration_failed",
        }
    }
}

/// Scheduling state of a Harness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheduling {
    /// Not enabled yet.
    Paused,
    /// Enabled.
    Running,
    /// Closing.
    Closing,
}

/// Point-in-time view of live work: unfinished tasks and submissions, read on the Session line.
#[derive(Clone, Debug)]
pub struct HarnessInspection {
    /// Scheduling state.
    pub scheduling: Scheduling,
    /// Live tasks.
    pub tasks: Vec<TaskInspection>,
    /// Queued and placed submissions, in ID order.
    pub submissions: Vec<SubmissionRecord>,
}

/// Raw active transcript and derived model context.
#[derive(Clone, Debug, Default)]
pub struct ContextView {
    /// Newest applicable head marker, if any.
    pub head: Option<EntryRecord>,
    /// Raw active entries: the head marker followed by non-head entries from its head through the tail.
    pub entries: Vec<EntryRecord>,
    /// Per entry of `entries`, its model messages after edits and excluded stop reasons.
    pub contributions: Vec<Vec<Value>>,
    /// Model context for the next provider request.
    pub messages: Vec<Value>,
}

/// What a hook may use: committed reads and the asking task's memos.
#[derive(Clone)]
pub struct HookApi {
    /// The asking task.
    pub task_id: TaskId,
    /// Its conversation.
    pub conversation_id: ConversationId,
    /// The model layer.
    pub models: Models,
    pub(crate) runtime: super::runtime::TaskRuntime,
}

impl HookApi {
    /// Read a durable memo of the task.
    pub async fn memo(&self, name: &str, context: &Context) -> Result<Option<Value>> {
        self.runtime.memo(name, context).await
    }

    /// Store `candidate` unless a memo already exists; return the durable winner.
    pub async fn memo_or_set(
        &self,
        name: &str,
        candidate: Value,
        context: &Context,
    ) -> Result<Value> {
        self.runtime.memo_or_set(name, candidate, context).await
    }

    /// The committed value of a conversation or session document.
    pub fn read(&self) -> &Session {
        self.runtime.session()
    }
}

/// Hooks of the built-in generation task.
#[async_trait::async_trait]
pub trait GenerationHooks: Send + Sync {
    /// Before every request attempt, including recovery; the result is used for that request only.
    async fn before_request(
        &self,
        _messages: &[Value],
        _api: &HookApi,
        _context: &Context,
    ) -> Result<Option<Vec<Value>>> {
        Ok(None)
    }
    /// Every terminal provider message, before classification.
    async fn after_response(
        &self,
        _message: &Value,
        _api: &HookApi,
        _context: &Context,
    ) -> Result<()> {
        Ok(())
    }
    /// A final answer; the first `Some` appends a user message and continues the run.
    async fn on_yield(
        &self,
        _answer: &Value,
        _api: &HookApi,
        _context: &Context,
    ) -> Result<Option<UserInput>> {
        Ok(None)
    }
    /// After every tool of the round is terminal; `results` are the round's result entries in call order.
    async fn after_tools(
        &self,
        _assistant: EntryId,
        _results: &[EntryId],
        _api: &HookApi,
        _context: &Context,
    ) -> Result<()> {
        Ok(())
    }
}

/// A call as tool hooks see it; `parent` is set for a nested call.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolHookCall {
    /// Call id.
    pub id: String,
    /// Tool name.
    pub name: String,
    /// Arguments.
    pub arguments: Value,
    /// The calling task and call of a nested call.
    pub parent: Option<(TaskId, String)>,
}

/// Decision of `before_tool`.
#[derive(Clone, Debug, Default)]
pub struct BeforeToolDecision {
    /// Replace the call's arguments.
    pub arguments: Option<JsonObject>,
    /// Block the call with this reason; the first block wins.
    pub block: Option<String>,
}

/// Hooks of the built-in tool task, for model-issued and nested calls.
#[async_trait::async_trait]
pub trait ToolHooks: Send + Sync {
    /// Before intent; the first `block` wins, otherwise `arguments` replace the call's arguments. A throw blocks.
    async fn before_tool(
        &self,
        _call: &ToolHookCall,
        _api: &HookApi,
        _context: &Context,
    ) -> Result<Option<BeforeToolDecision>> {
        Ok(None)
    }
    /// After execution, before the result is committed; replaces the result.
    async fn after_tool(
        &self,
        _call: &ToolHookCall,
        _result: &ToolExecutionResult,
        _api: &HookApi,
        _context: &Context,
    ) -> Result<Option<ToolExecutionResult>> {
        Ok(None)
    }
}

/// What a compaction hook sees after range selection.
#[derive(Clone, Debug)]
pub struct CompactionPlan {
    /// Why it runs.
    pub reason: CompactionReason,
    /// The active entries the summary replaces, the head marker first.
    pub entries: Vec<EntryRecord>,
    /// Their model context, the summarizer's source.
    pub messages: Vec<Value>,
    /// First entry kept verbatim.
    pub first_kept: EntryId,
    /// Manual instructions.
    pub instructions: Option<String>,
}

/// Decision of `before_compact`.
#[derive(Clone, Debug)]
pub enum CompactionDecision {
    /// Do not compact.
    Decline,
    /// Use this summary instead of calling the model.
    Summary(String),
}

/// Hooks of the built-in compaction task.
#[async_trait::async_trait]
pub trait CompactionHooks: Send + Sync {
    /// After range selection, before summarizing; the first decision wins.
    async fn before_compact(
        &self,
        _plan: &CompactionPlan,
        _api: &HookApi,
        _context: &Context,
    ) -> Result<Option<CompactionDecision>> {
        Ok(None)
    }
}

/// A fresh empty `pi.usage`-shaped message usage, for tests and hooks.
pub fn empty_usage() -> Value {
    zero_usage()
}
