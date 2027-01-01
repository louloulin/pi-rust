//! The built-in tool task: resolves the called tool, validates, runs `before_tool`, records intent, executes, runs
//! `after_tool`, and settles the result. Port of `harness/tool.ts`.
//!
//! Deviations: arguments are validated by `pi_agent_core::validate_tool_arguments`, a smaller validator than the
//! TypeScript one that does no coercion; `structuredOutputSchema` is checked with it too. Tool progress byte
//! accounting uses a prefix check instead of the bounded overlap search.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use futures::future::{try_join_all, BoxFuture, Shared};
use futures::FutureExt;
use parking_lot::Mutex;
use pi_chord::context::{await_with_context, Context};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::coerce::coerce_arguments;
use super::live::{
    clear_progress, finish_slot, read_live, tool_slot, update_live, write_live, NestedToolSummary,
    ToolSlot,
};
use super::models::Models;
use super::output::{
    bound_output, Chunk, OutputBuffer, OutputLimits, OutputSkip, Progress, Retain,
    PROGRESS_BYTES_PER_SECOND,
};
use super::registry::RegistrySnapshot;
use super::runtime::TaskRuntime;
use super::task::{define_task, input_of, state_of, NextTaskState, RunningTask, Task};
use super::types::{
    Agent, ExecutionEnv, HookApi, HookHandlers, NestedToolExecutionResult, Replay, ToolControl,
    ToolDiagnostic, ToolExecutionResult, ToolHookCall, ToolRegistration,
};
use super::usage::{record_usage, UsageBucket};
use crate::documents::{define_doc_family, DocToken};
use crate::entries::TOOL_RESULT_ENTRY_KIND;
use crate::error::{Error, Result};
use crate::ids::{ConversationId, EntryId, TaskId};
use crate::session::Tx;
use crate::truncate::{utf8_byte_length, DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES};
use crate::types::{
    DocumentSemantics, EntryDraft, EntryRecord, JsonObject, TaskAbortReason, TaskOptions,
    TaskOutcome, TaskOutcomeError, TaskOwnership, TaskRecord,
};

/// A model-issued call, read from its assistant entry, or a nested call a running tool made through
/// `execute_tool()`, whose call the input carries because no entry holds it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum ToolTaskInput {
    /// Read from the assistant entry.
    Model {
        /// The tool-calling answer.
        assistant: EntryId,
        /// Call id.
        call_id: String,
    },
    /// Made by a running tool.
    Nested {
        /// The calling task.
        parent: TaskId,
        /// The calling call.
        parent_call_id: String,
        /// Key within the caller.
        key: String,
        /// The call (`toolCall` JSON).
        call: Value,
        /// `false`: commit no running output, details, or diagnostics to the slot; the result still gets them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progress: Option<bool>,
    },
}

/// Checkpoint of a tool task.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "lowercase")]
pub enum ToolTaskCheckpoint {
    /// Resolve, validate, record intent.
    Call,
    /// Durable intent: the final arguments and the replay policy recorded before execution.
    Execute {
        /// The arguments the call runs with.
        arguments: JsonObject,
        /// Replay policy at intent time.
        replay: Replay,
    },
}

/// Memo of a tool task that made a nested call, in any attempt, committed before the first admission of each attempt:
/// only then can `pi.live` hold slots below it, which settling removes.
const MADE_NESTED_CALLS: &str = "pi.tool.madeNestedCalls";

static NESTED_CALL_DOC: LazyLock<DocToken> = LazyLock::new(|| {
    define_doc_family("pi.tool.nested-call", 1, DocumentSemantics::Task, |_| {
        JsonObject::new()
    })
    .build()
    .expect("pi.tool.nested-call definition is valid")
});

/// The nested calls of a tool call, a task-scoped family of the calling task keyed by the nested call's key. Members
/// are `{ taskId?, result? }`.
pub fn nested_call_doc() -> &'static DocToken {
    &NESTED_CALL_DOC
}

static TOOL_TASK: LazyLock<Task> = LazyLock::new(|| {
    define_task(
        "pi.tool",
        2,
        |_| Ok(serde_json::to_value(ToolTaskCheckpoint::Call)?),
        abort,
    )
    // Version 1 had only model-issued calls.
    .migrate(|input, checkpoint, _| {
        let mut input = input.clone();
        if let Some(object) = input.as_object_mut() {
            object.insert("kind".into(), json!("model"));
        }
        Ok((input, checkpoint.clone()))
    })
    .phase("call", call_phase)
    .phase("execute", execute_phase)
    .build()
});

/// The built-in tool task definition.
pub fn tool_task() -> &'static Task {
    &TOOL_TASK
}

/// How a tool task ends; the result entry is appended either way. `failed` (execution threw or was interrupted)
/// records cancellation intent for the conversations the call owns; a result with `is_error` still completes.
#[derive(Clone, Debug)]
enum Ending {
    Completed,
    Aborted,
    Failed(String),
}

/// The called tool: among the tools the model is offered for a model-issued call, else among those tools may call.
async fn resolve_tool(
    runtime: &TaskRuntime,
    input: &ToolTaskInput,
    name: &str,
    context: &Context,
) -> Result<Option<ToolRegistration>> {
    let agent: Agent = runtime.agent(context).await?;
    let tools = if matches!(input, ToolTaskInput::Model { .. }) {
        agent.tools
    } else {
        agent.callable
    };
    Ok(tools.into_iter().find(|tool| tool.name == name))
}

/// The call: from the input for a nested call, which hooks see with its parent, else from the assistant entry.
async fn read_call(
    runtime: &TaskRuntime,
    input: &ToolTaskInput,
    context: &Context,
) -> Result<ToolHookCall> {
    match input {
        ToolTaskInput::Nested {
            parent,
            parent_call_id,
            call,
            ..
        } => Ok(ToolHookCall {
            id: super::messages::call_id(call).to_owned(),
            name: super::messages::call_name(call).to_owned(),
            arguments: call.get("arguments").cloned().unwrap_or_else(|| json!({})),
            parent: Some((*parent, parent_call_id.clone())),
        }),
        ToolTaskInput::Model { assistant, call_id } => {
            let entry = runtime
                .entry_of(crate::entries::ASSISTANT_ENTRY_KIND, *assistant, context)
                .await?;
            let message = entry
                .and_then(|entry| entry.model)
                .and_then(|model| model.into_iter().next());
            let call = message
                .filter(|message| super::messages::role(message) == "assistant")
                .and_then(|message| {
                    super::messages::tool_calls(&message)
                        .into_iter()
                        .find(|call| super::messages::call_id(call) == call_id)
                });
            let Some(call) = call else {
                return Err(Error::msg(format!(
                    "Entry {assistant} has no tool call {call_id}"
                )));
            };
            Ok(ToolHookCall {
                id: call_id.clone(),
                name: super::messages::call_name(&call).to_owned(),
                arguments: call.get("arguments").cloned().unwrap_or_else(|| json!({})),
                parent: None,
            })
        }
    }
}

fn hook_api(runtime: &TaskRuntime) -> HookApi {
    HookApi {
        task_id: runtime.task_id(),
        conversation_id: runtime.conversation_id(),
        models: runtime.models(),
        runtime: runtime.clone(),
    }
}

fn definition_of(tool: &ToolRegistration, parameters: &Value) -> pi_protocol::ToolDefinition {
    pi_protocol::ToolDefinition {
        name: tool.name.clone(),
        label: tool.name.clone(),
        description: tool.description.clone(),
        parameters: parameters.clone(),
        metadata: None,
    }
}

/// Arguments coerced and validated against the tool's schema (`validateToolArguments`): `"5"` becomes `5` for a
/// number property before the check, and the coerced arguments are what the tool runs with.
fn validate(tool: &ToolRegistration, args: &JsonObject) -> std::result::Result<JsonObject, String> {
    let coerced = coerce_arguments(&tool.parameters, Value::Object(args.clone()));
    pi_agent_core::validate_tool_arguments(&definition_of(tool, &tool.parameters), &coerced)?;
    match coerced {
        Value::Object(object) => Ok(object),
        _ => Ok(args.clone()),
    }
}

fn invalid(message: &str) -> ToolExecutionResult {
    harness_error("invalid_arguments", message)
}

async fn call_phase(task: RunningTask, runtime: TaskRuntime, context: Context) -> Result<()> {
    let input: ToolTaskInput = input_of(&task)?;
    let call = read_call(&runtime, &input, &context).await?;
    let Some(tool) = resolve_tool(&runtime, &input, &call.name, &context).await? else {
        let error = harness_error(
            "tool_unavailable",
            &format!("Tool {} is not available", call.name),
        );
        return settle(
            &runtime,
            &input,
            &call,
            Ending::Completed,
            move |_| error,
            &context,
            None,
        )
        .await;
    };
    let mut args = match &call.arguments {
        Value::Object(object) => object.clone(),
        _ => JsonObject::new(),
    };
    if let Some(prepare) = &tool.prepare_arguments {
        match prepare(&Value::Object(args.clone())) {
            Ok(Value::Object(prepared)) => args = prepared,
            Ok(_) => {
                let error = invalid("prepareArguments must return an object");
                return settle(
                    &runtime,
                    &input,
                    &call,
                    Ending::Completed,
                    move |_| error,
                    &context,
                    None,
                )
                .await;
            }
            Err(message) => {
                let error = invalid(&message);
                return settle(
                    &runtime,
                    &input,
                    &call,
                    Ending::Completed,
                    move |_| error,
                    &context,
                    None,
                )
                .await;
            }
        }
    }
    match validate(&tool, &args) {
        Ok(coerced) => args = coerced,
        Err(message) => {
            let error = invalid(&message);
            return settle(
                &runtime,
                &input,
                &call,
                Ending::Completed,
                move |_| error,
                &context,
                None,
            )
            .await;
        }
    }
    let mut block: Option<String> = None;
    for handlers in runtime.hook_handlers(&context).await? {
        let HookHandlers::Tool(hooks) = handlers else {
            continue;
        };
        if block.is_some() {
            continue;
        }
        let hook_call = ToolHookCall {
            arguments: Value::Object(args.clone()),
            ..call.clone()
        };
        match hooks
            .before_tool(&hook_call, &hook_api(&runtime), &context)
            .await
        {
            Ok(Some(decision)) => {
                if let Some(reason) = decision.block {
                    block = Some(reason);
                } else if let Some(replaced) = decision.arguments {
                    args = replaced;
                }
            }
            Ok(None) => {}
            Err(error) => {
                if runtime.signal().is_aborted() {
                    return Err(error);
                }
                block = Some(error.to_string());
            }
        }
    }
    if let Some(reason) = block {
        let blocked = harness_error("blocked", &format!("Tool call blocked: {reason}"));
        return settle(
            &runtime,
            &input,
            &call,
            Ending::Completed,
            move |_| blocked,
            &context,
            None,
        )
        .await;
    }
    match validate(&tool, &args) {
        Ok(coerced) => args = coerced,
        Err(message) => {
            let error = invalid(&message);
            return settle(
                &runtime,
                &input,
                &call,
                Ending::Completed,
                move |_| error,
                &context,
                None,
            )
            .await;
        }
    }
    let conversation_id = runtime.conversation_id();
    let task_id = runtime.task_id();
    // A nested slot shows the arguments the call runs with, which repair, hooks, and coercion may have changed.
    let changed = match &input {
        ToolTaskInput::Nested { call, .. } => {
            call.get("arguments") != Some(&Value::Object(args.clone()))
        }
        ToolTaskInput::Model { .. } => false,
    };
    let replay = tool.replay.unwrap_or(Replay::Unsafe);
    let final_args = args.clone();
    runtime
        .commit(
            move |tx, _| async move {
                update_live(&tx, conversation_id, |live| {
                    if let Some(slot) = tool_slot(live, task_id) {
                        slot.status = "running".into();
                        if changed && slot.is_nested() {
                            slot.arguments = Some(final_args.clone());
                        }
                    }
                })
                .await?;
                Ok(Some(NextTaskState::running(
                    &ToolTaskCheckpoint::Execute {
                        arguments: final_args,
                        replay,
                    },
                )?))
            },
            &context,
        )
        .await?;
    run(&runtime, &input, &call, &tool, args, &context).await
}

/// Recovery after intent: rerun only when the stored and the current policy both say `safe`.
async fn execute_phase(task: RunningTask, runtime: TaskRuntime, context: Context) -> Result<()> {
    let input: ToolTaskInput = input_of(&task)?;
    let ToolTaskCheckpoint::Execute { arguments, replay } = state_of(&task)? else {
        return Err(Error::msg("tool execute has another checkpoint"));
    };
    let call = read_call(&runtime, &input, &context).await?;
    let tool = resolve_tool(&runtime, &input, &call.name, &context).await?;
    if let (Replay::Safe, Some(tool)) = (
        replay,
        tool.as_ref()
            .filter(|tool| tool.replay == Some(Replay::Safe)),
    ) {
        // The rerun reports from scratch; clear what the interrupted attempt published.
        let conversation_id = runtime.conversation_id();
        let task_id = runtime.task_id();
        runtime
            .commit(
                move |tx, _| async move {
                    update_live(&tx, conversation_id, |live| {
                        if let Some(slot) = tool_slot(live, task_id) {
                            clear_progress(slot);
                        }
                    })
                    .await?;
                    Ok(None)
                },
                &context,
            )
            .await?;
        return run(&runtime, &input, &call, tool, arguments, &context).await;
    }
    let message = format!(
        "Tool {} was interrupted and may have partially run",
        call.name
    );
    // `failed` records cancellation intent, so the call's owned conversations, left unsupervised, are aborted.
    let ending = Ending::Failed(message.clone());
    settle(
        &runtime,
        &input,
        &call,
        ending,
        move |slot| from_slot(slot, "interrupted", &message),
        &context,
        None,
    )
    .await
}

async fn abort(task: RunningTask, runtime: TaskRuntime, context: Context) -> Result<()> {
    let input: ToolTaskInput = input_of(&task)?;
    let call = read_call(&runtime, &input, &context).await?;
    let checkpoint: ToolTaskCheckpoint = state_of(&task)?;
    // Abandoned after a restart (`TaskOptions::abandon_on_restart`): say whether the call may have run.
    let (code, message) = if task.abort_reason != Some(TaskAbortReason::Restart) {
        ("aborted", format!("Tool {} was aborted", call.name))
    } else if matches!(checkpoint, ToolTaskCheckpoint::Execute { .. }) {
        (
            "interrupted",
            format!(
                "Tool {} was interrupted by a restart and may have partially run",
                call.name
            ),
        )
    } else {
        (
            "abandoned",
            format!(
                "Tool {} was not started: its caller ended with a restart",
                call.name
            ),
        )
    };
    settle(
        &runtime,
        &input,
        &call,
        Ending::Aborted,
        move |slot| from_slot(slot, code, &message),
        &context,
        None,
    )
    .await
}

// ─── Execution ────────────────────────────────────────────────────────────────────────────────

/// What a running tool reported through its api: output, the last details, and diagnostics.
struct Reported {
    output: OutputBuffer,
    diagnostics: Vec<ToolDiagnostic>,
    details: Option<Value>,
}

/// Sliding-window parameters for tail-retaining tools that skip output themselves.
#[derive(Clone, Copy, Debug)]
pub struct OutputWindow {
    /// Most bytes.
    pub max_bytes: usize,
    /// Most lines.
    pub max_lines: usize,
    /// Least interval between progress commits.
    pub min_interval_ms: u64,
    /// Pacing rate of progress commits.
    pub bytes_per_second: u64,
}

/// Options of [`ToolExecutionApi::execute_tool`].
#[derive(Clone, Debug, Default)]
pub struct ExecuteToolOptions {
    /// Stable key; a rerun that calls with the same key reattaches. Default: the order of this invocation's calls.
    pub key: Option<String>,
    /// `Some(false)`: no running progress in the slot.
    pub progress: Option<bool>,
}

type Admission = Shared<BoxFuture<'static, Result<TaskId>>>;

struct ApiShared {
    runtime: TaskRuntime,
    call_id: String,
    reported: Arc<Mutex<Reported>>,
    progress: Progress,
    ended: AtomicBool,
    sequence: AtomicU64,
    /// `None` once the invocation ended; no admission starts after that.
    admissions: Mutex<Option<Vec<Admission>>>,
    made_nested: tokio::sync::Mutex<bool>,
    resumes: bool,
}

/// What a running tool may use. Every operation fails after the call settles.
#[derive(Clone)]
pub struct ToolExecutionApi {
    /// The tool task.
    pub task_id: TaskId,
    /// Its conversation.
    pub conversation_id: ConversationId,
    /// The call.
    pub call_id: String,
    /// Registry snapshot of the phase.
    pub registry: RegistrySnapshot,
    /// The model layer.
    pub models: Models,
    /// The conversation's environment, built for this call.
    pub env: Option<Arc<dyn ExecutionEnv>>,
    /// Window of a tail-retaining tool.
    pub output_window: Option<OutputWindow>,
    shared: Arc<ApiShared>,
}

impl ToolExecutionApi {
    fn assert_live(&self) -> Result<()> {
        if self.shared.ended.load(Ordering::SeqCst) {
            return Err(Error::msg(format!(
                "Tool call {} has settled",
                self.shared.call_id
            )));
        }
        Ok(())
    }

    /// The task runtime of the call.
    pub fn runtime(&self) -> &TaskRuntime {
        &self.shared.runtime
    }

    /// The conversation's agent, fixed for the phase.
    pub async fn agent(&self, context: &Context) -> Result<Agent> {
        self.assert_live()?;
        self.shared.runtime.agent(context).await
    }

    /// Stream output of the call; `skipped` is output omitted right before the chunk (tail retention only).
    pub fn output(&self, chunk: Chunk<'_>, skipped: Option<OutputSkip>) -> Result<()> {
        self.assert_live()?;
        let accepted = self.shared.reported.lock().output.push(chunk, skipped)?;
        if accepted {
            self.shared.progress.mark();
        }
        Ok(())
    }

    /// The retained output so far and whether anything was dropped.
    pub fn retained_output(&self) -> Result<(String, bool)> {
        self.assert_live()?;
        let retained = self.shared.reported.lock().output.snapshot();
        Ok((retained.text, retained.dropped_bytes > 0))
    }

    /// Record a diagnostic.
    pub fn diagnostic(&self, diagnostic: ToolDiagnostic) -> Result<()> {
        self.assert_live()?;
        self.shared.reported.lock().diagnostics.push(diagnostic);
        self.shared.progress.mark();
        Ok(())
    }

    /// Publish `value` as the call's details and resolve once a progress commit includes it.
    pub async fn details(&self, value: Value, context: &Context) -> Result<()> {
        self.assert_live()?;
        if let Some(signal) = context.abort_signal() {
            if let Some(reason) = signal.reason() {
                return Err(Error::Aborted(pi_chord::context::AbortError::new(reason)));
            }
        }
        self.shared.reported.lock().details = Some(value);
        let committed = self.shared.progress.mark_and_wait();
        let waited = async move {
            match committed.await {
                Ok(result) => result,
                Err(_) => Ok(()),
            }
        };
        await_with_context(waited, context)
            .await
            .map_err(Error::Aborted)?
    }

    /// Commit `change` on the Session line.
    pub async fn commit<T, F, Fut>(&self, change: F, context: &Context) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(Tx) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    {
        self.assert_live()?;
        self.shared
            .runtime
            .commit_value(move |tx, _| change(tx), context)
            .await
    }

    /// Read a durable memo of the tool task.
    pub async fn memo(&self, name: &str, context: &Context) -> Result<Option<Value>> {
        self.shared.runtime.memo(name, context).await
    }

    /// Store `candidate` unless a memo exists; returns the durable winner.
    pub async fn memo_or_set(
        &self,
        name: &str,
        candidate: Value,
        context: &Context,
    ) -> Result<Value> {
        self.shared
            .runtime
            .memo_or_set(name, candidate, context)
            .await
    }

    /// Create a task in the tool's conversation, in the commit of its own. A task-owned child of a tool that cannot
    /// resume is abandoned on restart.
    pub async fn create_task(
        &self,
        task: &Task,
        input: Value,
        mut options: TaskOptions,
        context: &Context,
    ) -> Result<TaskId> {
        self.assert_live()?;
        if matches!(options.ownership, TaskOwnership::Task(_))
            && !self.shared.resumes
            && options.abandon_on_restart.is_none()
        {
            options.abandon_on_restart = Some(true);
        }
        let task = task.clone();
        self.shared
            .runtime
            .commit_value(
                move |tx, _| async move { tx.create_task(&task, input, options).await },
                context,
            )
            .await
    }

    /// Run a tool that tools may call as a nested call of this one and wait for its result.
    pub async fn execute_tool(
        &self,
        name: &str,
        args: JsonObject,
        context: &Context,
        options: ExecuteToolOptions,
    ) -> Result<NestedToolExecutionResult> {
        self.assert_live()?;
        let key = match &options.key {
            Some(key) => {
                check_key(key)?;
                key.clone()
            }
            None => (self.shared.sequence.fetch_add(1, Ordering::SeqCst) + 1).to_string(),
        };
        let shared = self.shared.clone();
        let tool_name = name.to_owned();
        let admission_context = context.clone();
        let admission: Admission = async move {
            // The memo first, once per attempt; a failed one is tried again by the next call.
            {
                let mut done = shared.made_nested.lock().await;
                if !*done {
                    shared
                        .runtime
                        .memo_or_set(MADE_NESTED_CALLS, Value::Bool(true), &admission_context)
                        .await?;
                    *done = true;
                }
            }
            start_nested_call(
                &shared.runtime,
                &shared.call_id,
                &tool_name,
                args,
                &key,
                options.progress,
                !shared.resumes,
                &admission_context,
            )
            .await
        }
        .boxed()
        .shared();
        {
            // Registered now, so settlement waits for it; none after the call ended.
            let mut admissions = self.shared.admissions.lock();
            match admissions.as_mut() {
                Some(list) => list.push(admission.clone()),
                None => {
                    return Err(Error::msg(format!(
                        "Tool call {} has settled",
                        self.shared.call_id
                    )))
                }
            }
        }
        let id = admission.await?;
        let settled = self.shared.runtime.wait_for_task(id, context).await?;
        let key = nested_key_of(&settled)?;
        let stored = self
            .shared
            .runtime
            .snapshot_family(
                nested_call_doc(),
                self.shared.runtime.task_id(),
                &key,
                context,
            )
            .await?
            .and_then(|state| state.get("result").cloned());
        match stored {
            Some(stored) => Ok(serde_json::from_value(stored)?),
            None => Ok(fallback_result(id, name, &settled)),
        }
    }
}

fn nested_key_of(record: &TaskRecord) -> Result<String> {
    match serde_json::from_value::<ToolTaskInput>(record.input.clone())? {
        ToolTaskInput::Nested { key, .. } => Ok(key),
        ToolTaskInput::Model { .. } => Err(Error::msg(format!(
            "Task {} is not a nested call",
            record.id
        ))),
    }
}

/// Execute with the resolved implementation, then settle its result.
async fn run(
    runtime: &TaskRuntime,
    input: &ToolTaskInput,
    call: &ToolHookCall,
    tool: &ToolRegistration,
    args: JsonObject,
    context: &Context,
) -> Result<()> {
    let limits = OutputLimits {
        max_bytes: tool
            .output_limits
            .and_then(|limits| limits.max_bytes)
            .unwrap_or(DEFAULT_MAX_BYTES),
        max_lines: tool
            .output_limits
            .and_then(|limits| limits.max_lines)
            .unwrap_or(DEFAULT_MAX_LINES),
        retain: tool
            .output_limits
            .and_then(|limits| limits.retain)
            .unwrap_or(Retain::Head),
    };
    let reported = Arc::new(Mutex::new(Reported {
        output: OutputBuffer::new(limits),
        diagnostics: Vec::new(),
        details: None,
    }));
    let streams = match input {
        ToolTaskInput::Model { .. } => true,
        ToolTaskInput::Nested { progress, .. } => *progress != Some(false),
    };
    let progress = publish_progress(runtime, reported.clone(), streams, context);
    // A caller that can rerun reattaches to its nested calls and child tasks after a restart; any other caller never
    // resumes, so they are abandoned.
    let resumes = tool.replay == Some(Replay::Safe);
    let shared = Arc::new(ApiShared {
        runtime: runtime.clone(),
        call_id: call.id.clone(),
        reported: reported.clone(),
        progress: progress.clone(),
        ended: AtomicBool::new(false),
        sequence: AtomicU64::new(0),
        admissions: Mutex::new(Some(Vec::new())),
        made_nested: tokio::sync::Mutex::new(false),
        resumes,
    });
    let result: ToolExecutionResult;
    let mut ending = Ending::Completed;
    let mut duration_ms: Option<u64> = None;
    let attempt = async {
        // Built for this call, so a rerun after recovery gets the conversation's environment at that time.
        let env = runtime.env(context).await?;
        let api = ToolExecutionApi {
            task_id: runtime.task_id(),
            conversation_id: runtime.conversation_id(),
            call_id: call.id.clone(),
            registry: runtime.registry(),
            models: runtime.models(),
            env,
            output_window: (limits.retain == Retain::Tail).then(|| OutputWindow {
                max_bytes: limits.max_bytes,
                max_lines: limits.max_lines,
                min_interval_ms: runtime.settings().progress.output_interval_ms,
                bytes_per_second: PROGRESS_BYTES_PER_SECOND,
            }),
            shared: shared.clone(),
        };
        let started = Instant::now();
        let executed = (tool.execute)(args, api, context.clone()).await;
        duration_ms = Some(started.elapsed().as_millis() as u64);
        executed
    };
    match attempt.await {
        Ok(executed) => result = executed,
        Err(error) => {
            if runtime.signal().is_aborted() {
                shared.ended.store(true, Ordering::SeqCst);
                shared.admissions.lock().take();
                for waiter in progress.stop().await {
                    let _ = waiter.send(Err(error.clone()));
                }
                return Err(error);
            }
            result = ToolExecutionResult {
                is_error: Some(true),
                diagnostics: Some(vec![ToolDiagnostic::error("tool_error", error.to_string())]),
                ..Default::default()
            };
            // A throw, from `execute()` or from building the environment, ends the task `failed`, which cancels what the
            // call owned; it no longer supervises it. The error text is already in the result.
            ending = Ending::Failed(format!("Tool {} threw", call.name));
        }
    }
    shared.ended.store(true, Ordering::SeqCst);
    // No admission starts after `ended`; let those underway commit, so settlement aborts and lists their calls.
    let admissions = shared.admissions.lock().take().unwrap_or_default();
    for admission in admissions {
        let _ = admission.await;
    }
    reported.lock().output.end();
    // Details still waiting for a progress commit settle with the terminal commit, the final flush.
    let pending = progress.stop().await;
    let settled = match final_result(
        runtime, input, call, tool, result, &reported, limits, context,
    )
    .await
    {
        Ok(final_result) => {
            let for_settle = final_result;
            settle(
                runtime,
                input,
                call,
                ending,
                move |_| for_settle,
                context,
                duration_ms,
            )
            .await
        }
        Err(error) => Err(error),
    };
    match settled {
        Ok(()) => {
            for waiter in pending {
                let _ = waiter.send(Ok(()));
            }
            Ok(())
        }
        Err(error) => {
            for waiter in pending {
                let _ = waiter.send(Err(error.clone()));
            }
            Err(error)
        }
    }
}

/// Throttled commits of what the tool reported into its slot, each writing only what changed since the last one;
/// none when `enabled` is false.
fn publish_progress(
    runtime: &TaskRuntime,
    reported: Arc<Mutex<Reported>>,
    enabled: bool,
    context: &Context,
) -> Progress {
    #[derive(Default)]
    struct Written {
        text: String,
        details: Option<Value>,
        diagnostics: usize,
    }
    let written = Arc::new(Mutex::new(Written::default()));
    let write_runtime = runtime.clone();
    let write_context = context.clone();
    let error_runtime = runtime.clone();
    let interval = runtime.settings().progress.output_interval_ms;
    Progress::new(
        move || {
            let reported = reported.clone();
            let written = written.clone();
            let runtime = write_runtime.clone();
            let context = write_context.clone();
            async move {
                if !enabled {
                    return Ok(0);
                }
                // Capture everything synchronously: the tool keeps reporting while the commit is in flight.
                let (snapshot, details, diagnostics) = {
                    let mut reported = reported.lock();
                    (
                        reported.output.snapshot(),
                        reported.details.clone(),
                        reported.diagnostics.clone(),
                    )
                };
                let (previous_text, previous_details, previous_count) = {
                    let written = written.lock();
                    (
                        written.text.clone(),
                        written.details.clone(),
                        written.diagnostics,
                    )
                };
                let added: Vec<ToolDiagnostic> =
                    diagnostics[previous_count.min(diagnostics.len())..].to_vec();
                let details_changed = details != previous_details;
                let mut bytes: u64 = 0;
                if snapshot.text != previous_text {
                    let shared = if snapshot.text.starts_with(&previous_text) {
                        previous_text.len()
                    } else {
                        pi_chord::delta::overlap(&previous_text, &snapshot.text, 65_536)
                    };
                    bytes += utf8_byte_length(snapshot.text.get(shared..).unwrap_or(&snapshot.text))
                        as u64;
                }
                if details_changed {
                    bytes += utf8_byte_length(&serde_json::to_string(&details).unwrap_or_default())
                        as u64;
                }
                if !added.is_empty() {
                    bytes +=
                        utf8_byte_length(&serde_json::to_string(&added).unwrap_or_default()) as u64;
                }
                let conversation_id = runtime.conversation_id();
                let task_id = runtime.task_id();
                let text = snapshot.text.clone();
                let written_text = snapshot.text.clone();
                let details_now = details.clone();
                let (dropped_bytes, dropped_lines) =
                    (snapshot.dropped_bytes as u64, snapshot.dropped_lines as u64);
                runtime
                    .commit_value(
                        move |tx, _| async move {
                            update_live(&tx, conversation_id, |live| {
                                let Some(slot) = tool_slot(live, task_id) else {
                                    return;
                                };
                                if slot.output.as_deref().unwrap_or("") != text {
                                    slot.output = Some(text.clone());
                                }
                                if dropped_bytes > 0 {
                                    slot.dropped_bytes = Some(dropped_bytes);
                                }
                                if dropped_lines > 0 {
                                    slot.dropped_lines = Some(dropped_lines);
                                }
                                if details_changed && details_now.is_some() {
                                    slot.details = details_now.clone();
                                }
                                if !added.is_empty() {
                                    slot.diagnostics
                                        .get_or_insert_with(Vec::new)
                                        .extend(added.iter().cloned());
                                }
                            })
                            .await
                        },
                        &context,
                    )
                    .await?;
                *written.lock() = Written {
                    text: written_text,
                    details,
                    diagnostics: diagnostics.len(),
                };
                Ok(bytes)
            }
            .boxed()
        },
        move |error| {
            // Rejections after an abort mark or close are expected; the committed state stays consistent.
            if !error_runtime.signal().is_aborted() {
                let _ = error_runtime.report(error.clone());
            }
        },
        interval,
    )
}

/// The settled result: the tool's result with the retained output and last details as fallbacks, its diagnostics after
/// those reported through the api, `after_tool` applied, explicit text bounded, and `structured_output` checked against
/// the tool's schema, with the Harness's diagnostics last. A nested call whose `structured_output` breaks the contract
/// gets an error result without it; a model-issued call only loses it, and the break is reported to the host.
#[allow(clippy::too_many_arguments)]
async fn final_result(
    runtime: &TaskRuntime,
    input: &ToolTaskInput,
    call: &ToolHookCall,
    tool: &ToolRegistration,
    result: ToolExecutionResult,
    reported: &Arc<Mutex<Reported>>,
    limits: OutputLimits,
    context: &Context,
) -> Result<ToolExecutionResult> {
    let nested = matches!(input, ToolTaskInput::Nested { .. });
    let mut harness: Vec<ToolDiagnostic> = Vec::new();
    let retained = if result.output.is_none() {
        Some(reported.lock().output.snapshot())
    } else {
        None
    };
    let output: Vec<Value> = match &retained {
        None => result.output.clone().unwrap_or_default(),
        Some(retained) if retained.text.is_empty() => Vec::new(),
        Some(retained) => vec![json!({"type": "text", "text": retained.text})],
    };
    let (reported_details, reported_diagnostics) = {
        let reported = reported.lock();
        (reported.details.clone(), reported.diagnostics.clone())
    };
    let mut diagnostics = reported_diagnostics;
    diagnostics.extend(result.diagnostics.clone().unwrap_or_default());
    let mut final_result = ToolExecutionResult {
        output: Some(output.clone()),
        details: result.details.clone().or(reported_details),
        diagnostics: Some(diagnostics),
        ..result
    };
    for handlers in runtime.hook_handlers(context).await? {
        if let HookHandlers::Tool(hooks) = handlers {
            if let Some(replaced) = hooks
                .after_tool(call, &final_result, &hook_api(runtime), context)
                .await?
            {
                final_result = replaced;
            }
        }
    }
    // The retained output's truncation applies only while after_tool kept that output.
    if let Some(retained) = &retained {
        if retained.dropped_bytes > 0 && final_result.output.as_ref() == Some(&output) {
            harness.push(truncated(
                retained.dropped_lines,
                retained.dropped_bytes,
                Some(limits.retain),
            ));
        }
    }
    let (bounded, dropped_bytes, dropped_lines) =
        bound_content(final_result.output.as_deref().unwrap_or(&[]), limits);
    if dropped_bytes > 0 {
        harness.push(truncated(dropped_lines, dropped_bytes, Some(limits.retain)));
    }
    if let Some(broken) = structured_output_error(tool, &final_result) {
        final_result.structured_output = None;
        if nested {
            final_result.is_error = Some(true);
            harness.push(ToolDiagnostic::error("invalid_structured_output", broken));
        } else {
            // The model never sees structured output, so its call stands; the host learns of the broken tool.
            runtime.report(Error::msg(broken))?;
        }
    }
    // Programs get the tool's own value: without a schema, its output. The model reads only `output`, so model-issued
    // calls skip both.
    if nested && tool.structured_output_schema.is_none() {
        final_result.structured_output = Some(output_value(&bounded));
    }
    // A schema tool's error result without structured output has its text only in the output, which programs never
    // get: it becomes an error diagnostic unless one says what went wrong already.
    if nested
        && tool.structured_output_schema.is_some()
        && final_result.is_error == Some(true)
        && final_result.structured_output.is_none()
        && !final_result
            .diagnostics
            .iter()
            .flatten()
            .chain(harness.iter())
            .any(|diagnostic| diagnostic.severity == "error")
    {
        let text = text_items(&bounded).join("\n");
        if !text.is_empty() {
            harness.push(ToolDiagnostic::error("tool_error", text));
        }
    }
    let mut all = final_result.diagnostics.take().unwrap_or_default();
    all.extend(harness);
    final_result.output = Some(bounded);
    final_result.diagnostics = Some(all);
    Ok(final_result)
}

/// Why a result's `structured_output` breaks the tool's contract, or `None` when it keeps it.
fn structured_output_error(
    tool: &ToolRegistration,
    result: &ToolExecutionResult,
) -> Option<String> {
    let value = result.structured_output.as_ref();
    let Some(schema) = &tool.structured_output_schema else {
        return value.map(|_| {
            format!(
                "Tool {} returned structuredOutput but declares no structuredOutputSchema",
                tool.name
            )
        });
    };
    let Some(value) = value else {
        return if result.is_error == Some(true) {
            None
        } else {
            Some(format!("Tool {} returned no structuredOutput", tool.name))
        };
    };
    match pi_agent_core::validate_tool_arguments(&definition_of(tool, schema), value) {
        Ok(()) => None,
        Err(message) => {
            let first = message
                .lines()
                .find(|line| line.trim_start().starts_with("- "))
                .unwrap_or("root: invalid");
            Some(format!(
                "Tool {} returned structuredOutput that does not match its schema: {}",
                tool.name,
                first.trim_start().trim_start_matches("- ")
            ))
        }
    }
}

fn text_items(content: &[Value]) -> Vec<String> {
    content
        .iter()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|item| item.get("text").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

/// What programs get of a tool's output when it declares no schema: one text item as its string, one image as itself,
/// nothing as `""`, and anything else as the content list.
fn output_value(output: &[Value]) -> Value {
    match output {
        [] => Value::String(String::new()),
        [only] if only.get("type").and_then(Value::as_str) == Some("text") => {
            only.get("text").cloned().unwrap_or_default()
        }
        [only] => only.clone(),
        many => Value::Array(many.to_vec()),
    }
}

/// Bound the text of result content. When the joined text exceeds the limits, the text items are replaced by one
/// bounded item at the position of the first (head) or last (tail) text item; other content is kept.
fn bound_content(content: &[Value], limits: OutputLimits) -> (Vec<Value>, usize, usize) {
    let texts: Vec<usize> = content
        .iter()
        .enumerate()
        .filter(|(_, item)| item.get("type").and_then(Value::as_str) == Some("text"))
        .map(|(index, _)| index)
        .collect();
    let joined: String = text_items(content).concat();
    let bounded = bound_output(&joined, limits);
    if bounded.dropped_bytes == 0 {
        return (content.to_vec(), 0, 0);
    }
    let keep = if limits.retain == Retain::Head {
        texts.first()
    } else {
        texts.last()
    }
    .copied();
    let mut result = Vec::new();
    for (index, item) in content.iter().enumerate() {
        if !texts.contains(&index) {
            result.push(item.clone());
        } else if Some(index) == keep {
            let mut replaced = item.clone();
            replaced["text"] = Value::String(bounded.text.clone());
            result.push(replaced);
        }
    }
    (result, bounded.dropped_bytes, bounded.dropped_lines)
}

// ─── Settlement ───────────────────────────────────────────────────────────────────────────────

/// Commit the tool's terminal state and mark its slot done. A model-issued call appends its result entry and ends with
/// the entry ID; a nested call writes its result to the caller's nested-call document, records its usage, and ends
/// with a small receipt. Nested calls this call left running are aborted first, so they report into their slots before
/// the slots below the call leave `pi.live`. `build` receives the slot so interruption and abort can report the
/// durable partial output.
async fn settle<B>(
    runtime: &TaskRuntime,
    input: &ToolTaskInput,
    call: &ToolHookCall,
    ending: Ending,
    build: B,
    context: &Context,
    duration_ms: Option<u64>,
) -> Result<()>
where
    B: FnOnce(Option<&ToolSlot>) -> ToolExecutionResult + Send + 'static,
{
    // A crash in between leaves the call in `execute`: a safe rerun reattaches to the calls, an interruption ends here.
    // Every live nested call the task owns, also those an earlier attempt made and this one never called again.
    let nested_ids: Vec<TaskId> = runtime
        .owned_tasks(context)
        .await?
        .into_iter()
        .filter(|record| {
            record.kind == "pi.tool"
                && matches!(
                    serde_json::from_value(record.input.clone()),
                    Ok(ToolTaskInput::Nested { .. })
                )
        })
        .map(|record| record.id)
        .collect();
    // Read before the settling commit: no admission starts after `ended`, and those underway were awaited.
    let made_nested = runtime.memo(MADE_NESTED_CALLS, context).await? == Some(Value::Bool(true));
    // Mark them all before waiting for any: one may run until a sibling is cancelled.
    try_join_all(
        nested_ids
            .iter()
            .map(|id| runtime.abort_owned(*id, context)),
    )
    .await?;
    let conversation_id = runtime.conversation_id();
    let task_id = runtime.task_id();
    let timestamp = runtime.now()?;
    let input = input.clone();
    let call = call.clone();
    runtime
        .commit(
            move |tx, _| async move {
                let mut live = read_live(&tx, conversation_id).await?;
                let slot_before = tool_slot(&mut live, task_id).map(|slot| slot.clone());
                let result = build(slot_before.as_ref());
                let settled: Value;
                match &input {
                    ToolTaskInput::Nested { parent, key, .. } => {
                        let nested = nested_result(task_id, &result, duration_ms);
                        if let Some(usage) = &nested.usage {
                            record_usage(&tx, conversation_id, UsageBucket::Tools, &call.name, usage).await?;
                        }
                        // The caller is never terminal before its owned nested calls, so its document is open; another
                        // task in it is a bug, not a race.
                        let draft = tx.doc_family(nested_call_doc(), *parent, key, Value::Null).await?;
                        let mut state = draft.get()?;
                        if state.get("taskId") != Some(&serde_json::to_value(task_id)?) {
                            return Err(Error::msg(format!("Nested call {} is not in its caller's index", call.id)));
                        }
                        state.insert("result".into(), serde_json::to_value(&nested)?);
                        draft.replace(state)?;
                        if let Some(slot) = tool_slot(&mut live, task_id).filter(|slot| slot.is_nested()) {
                            finish_slot(slot);
                            slot.summary = Some(summary_of(&nested, result.output.as_deref().unwrap_or(&[])));
                        }
                        settled = json!({"kind": "nested"});
                    }
                    ToolTaskInput::Model { .. } => {
                        let call_json = json!({"type": "toolCall", "id": call.id, "name": call.name, "arguments": call.arguments});
                        let entry = append_tool_result(&tx, conversation_id, &call_json, &result, timestamp, duration_ms).await?;
                        if let Some(slot) = tool_slot(&mut live, task_id).filter(|slot| !slot.is_nested()) {
                            finish_slot(slot);
                            slot.entry = Some(entry.id);
                        }
                        let mut object = json!({"kind": "model", "entryId": entry.id});
                        if let (Some(control), true) = (&result.control, matches!(ending, Ending::Completed)) {
                            object["control"] = serde_json::to_value::<&ToolControl>(control)?;
                        }
                        settled = object;
                    }
                }
                // A call that made no nested calls, in any attempt, has no slots below it; skipping the scan keeps many
                // leaves linear.
                if made_nested {
                    super::live::remove_nested_slots(&mut live, task_id);
                }
                write_live(&tx, conversation_id, &live).await?;
                let outcome = match ending {
                    Ending::Aborted => TaskOutcome::Aborted { reason: None, result: Some(settled) },
                    Ending::Failed(message) => TaskOutcome::Failed {
                        error: TaskOutcomeError { message, detail: None },
                        result: Some(settled),
                    },
                    Ending::Completed => TaskOutcome::Completed { result: settled },
                };
                Ok(Some(NextTaskState::Terminal { outcome }))
            },
            context,
        )
        .await
}

/// A nested call's result, as stored and returned: strict JSON, without `output`, which only the model reads, and
/// without `control`, which only model-issued calls apply.
fn nested_result(
    task_id: TaskId,
    result: &ToolExecutionResult,
    duration_ms: Option<u64>,
) -> NestedToolExecutionResult {
    NestedToolExecutionResult {
        task_id,
        structured_output: result.structured_output.clone(),
        is_error: result.is_error.unwrap_or(false),
        details: result.details.clone(),
        diagnostics: result.diagnostics.clone().unwrap_or_default(),
        usage: result.usage.clone(),
        duration_ms,
    }
}

/// Create nested call `key` of the call `parent_call_id` in one commit: its tool task, owned by the calling task, its
/// slot, and its nested-call document. A key already made returns that call's task when it names the same tool and
/// arguments.
#[allow(clippy::too_many_arguments)]
async fn start_nested_call(
    runtime: &TaskRuntime,
    parent_call_id: &str,
    name: &str,
    args: JsonObject,
    key: &str,
    progress: Option<bool>,
    abandon_on_restart: bool,
    context: &Context,
) -> Result<TaskId> {
    let call = json!({"type": "toolCall", "id": format!("{parent_call_id}/{key}"), "name": name, "arguments": Value::Object(args.clone())});
    let parent = runtime.task_id();
    let conversation_id = runtime.conversation_id();
    let (parent_call_id, key, name) = (parent_call_id.to_owned(), key.to_owned(), name.to_owned());
    runtime
        .commit_value(
            move |tx, _| async move {
                // Opened, or created empty for a key not made yet.
                let draft = tx
                    .doc_family(nested_call_doc(), parent, &key, Value::Null)
                    .await?;
                let mut state = draft.get()?;
                if let Some(existing) = state
                    .get("taskId")
                    .and_then(|id| serde_json::from_value::<TaskId>(id.clone()).ok())
                {
                    let same = match tx
                        .task(existing)
                        .await?
                        .map(|record| serde_json::from_value::<ToolTaskInput>(record.input))
                    {
                        Some(Ok(ToolTaskInput::Nested { call: made, .. })) => {
                            super::messages::call_name(&made) == name
                                && made.get("arguments") == call.get("arguments")
                        }
                        _ => false,
                    };
                    if !same {
                        return Err(Error::msg(format!(
                            "Nested call {} was already made with another tool or other arguments",
                            super::messages::call_id(&call)
                        )));
                    }
                    return Ok(existing);
                }
                let task_input = ToolTaskInput::Nested {
                    parent,
                    parent_call_id: parent_call_id.clone(),
                    key: key.clone(),
                    call: call.clone(),
                    progress: if progress == Some(false) {
                        Some(false)
                    } else {
                        None
                    },
                };
                let mut options = TaskOptions::new(TaskOwnership::Task(parent));
                options.abandon_on_restart = Some(abandon_on_restart);
                let created = tx
                    .create_task(tool_task(), serde_json::to_value(task_input)?, options)
                    .await?;
                state.insert("taskId".into(), serde_json::to_value(created)?);
                draft.replace(state)?;
                let mut live = read_live(&tx, conversation_id).await?;
                live.nested_tools
                    .get_or_insert_with(Vec::new)
                    .push(ToolSlot {
                        call_id: super::messages::call_id(&call).to_owned(),
                        name,
                        status: "pending".into(),
                        task_id: Some(created),
                        parent_call_id: Some(parent_call_id),
                        parent_task_id: Some(parent),
                        arguments: Some(args),
                        ..Default::default()
                    });
                write_live(&tx, conversation_id, &live).await?;
                Ok(created)
            },
            context,
        )
        .await
}

/// What the caller gets for a nested call without a stored result: one the scheduler faulted or orphaned.
fn fallback_result(task_id: TaskId, name: &str, record: &TaskRecord) -> NestedToolExecutionResult {
    let (status, message) = match &record.state {
        crate::types::TaskState::Terminal {
            outcome: TaskOutcome::Faulted { error },
        } => ("faulted", format!("Tool {name} failed: {}", error.message)),
        crate::types::TaskState::Terminal {
            outcome: TaskOutcome::Orphaned { reason },
        } => (
            "orphaned",
            format!("Tool {name} could not resume: {reason}"),
        ),
        _ => ("ended", format!("Tool {name} ended without a result")),
    };
    NestedToolExecutionResult {
        task_id,
        structured_output: None,
        is_error: true,
        details: None,
        diagnostics: harness_error(status, &message)
            .diagnostics
            .unwrap_or_default(),
        usage: None,
        duration_ms: None,
    }
}

/// An error result from the slot's durable partial output, details, and diagnostics.
fn from_slot(slot: Option<&ToolSlot>, code: &str, message: &str) -> ToolExecutionResult {
    let mut diagnostics: Vec<ToolDiagnostic> = slot
        .and_then(|slot| slot.diagnostics.clone())
        .unwrap_or_default();
    let dropped_bytes = slot.and_then(|slot| slot.dropped_bytes).unwrap_or(0);
    if dropped_bytes > 0 {
        diagnostics.push(truncated(
            slot.and_then(|slot| slot.dropped_lines).unwrap_or(0) as usize,
            dropped_bytes as usize,
            None,
        ));
    }
    diagnostics.push(ToolDiagnostic::error(code, message));
    let output = match slot.and_then(|slot| slot.output.as_deref()) {
        None | Some("") => Vec::new(),
        Some(text) => vec![json!({"type": "text", "text": text})],
    };
    ToolExecutionResult {
        output: Some(output),
        is_error: Some(true),
        details: slot.and_then(|slot| slot.details.clone()),
        diagnostics: Some(diagnostics),
        ..Default::default()
    }
}

/// An error result the Harness writes itself: no content and one `error` diagnostic with `code`.
pub fn harness_error(code: &str, message: &str) -> ToolExecutionResult {
    ToolExecutionResult {
        output: Some(Vec::new()),
        is_error: Some(true),
        diagnostics: Some(vec![ToolDiagnostic::error(code, message)]),
        ..Default::default()
    }
}

/// The Harness's truncation diagnostic; `retain` is unknown when rebuilt from a slot after recovery.
fn truncated(dropped_lines: usize, dropped_bytes: usize, retain: Option<Retain>) -> ToolDiagnostic {
    let kept = match retain {
        None => "",
        Some(Retain::Head) => " to its beginning",
        Some(Retain::Tail) => " to its end",
    };
    ToolDiagnostic {
        severity: "warn".into(),
        code: Some("truncated".into()),
        message: format!(
            "Output truncated{kept}: {dropped_lines} lines, {dropped_bytes} bytes dropped"
        ),
    }
}

/// Error text a nested call's summary keeps.
const MAX_SUMMARY_ERROR_CHARS: usize = 500;

/// How a nested call ended, for its slot: error text, from its diagnostics or else its `output`, bounded.
fn summary_of(result: &NestedToolExecutionResult, output: &[Value]) -> NestedToolSummary {
    let error: String = if result.is_error {
        let errors: Vec<&str> = result
            .diagnostics
            .iter()
            .filter(|d| d.severity == "error")
            .map(|d| d.message.as_str())
            .collect();
        let text = if errors.is_empty() {
            text_items(output).join("\n")
        } else {
            errors.join("\n")
        };
        text.chars().take(MAX_SUMMARY_ERROR_CHARS).collect()
    } else {
        String::new()
    };
    NestedToolSummary {
        is_error: result.is_error,
        duration_ms: result.duration_ms,
        usage: result.usage.clone(),
        error: if error.is_empty() { None } else { Some(error) },
    }
}

/// Append a `pi.tool-result` entry. The content ends with the rendered diagnostics, so the stored message is exactly
/// what the model sees; `data` keeps the structured list. A result's usage is added to `pi.usage` in the same commit.
pub async fn append_tool_result(
    tx: &Tx,
    conversation_id: ConversationId,
    call: &Value,
    result: &ToolExecutionResult,
    timestamp: u64,
    duration_ms: Option<u64>,
) -> Result<EntryRecord> {
    let diagnostics = result.diagnostics.clone().unwrap_or_default();
    let mut content: Vec<Value> = result.output.clone().unwrap_or_default();
    if !diagnostics.is_empty() {
        content.push(json!({"type": "text", "text": render_diagnostics(&diagnostics)}));
    }
    let mut message = json!({
        "role": "toolResult",
        "toolCallId": super::messages::call_id(call),
        "toolName": super::messages::call_name(call),
        "content": content,
        "isError": result.is_error.unwrap_or(false),
        "timestamp": timestamp,
    });
    if let Some(details) = &result.details {
        message["details"] = details.clone();
    }
    if let Some(usage) = &result.usage {
        message["usage"] = usage.clone();
    }
    if let Some(duration) = duration_ms {
        message["durationMs"] = json!(duration);
    }
    if let Some(usage) = &result.usage {
        record_usage(
            tx,
            conversation_id,
            UsageBucket::Tools,
            super::messages::call_name(call),
            usage,
        )
        .await?;
    }
    let mut draft = EntryDraft::new(TOOL_RESULT_ENTRY_KIND);
    draft.model = Some(vec![message]);
    draft.data = Some(json!({"diagnostics": diagnostics}));
    tx.append_entry(conversation_id, draft).await
}

fn render_diagnostics(diagnostics: &[ToolDiagnostic]) -> String {
    let lines: Vec<String> = diagnostics
        .iter()
        .map(|d| format!("[{}] {}", d.severity, d.message))
        .collect();
    format!("<harness>\n{}\n</harness>", lines.join("\n"))
}

/// Explicit nested call keys are path segments of the call ID, so IDs of different nested calls never collide, and are
/// never plain positive integers, which default keys use.
fn check_key(key: &str) -> Result<()> {
    let positive_integer =
        !key.is_empty() && !key.starts_with('0') && key.bytes().all(|b| b.is_ascii_digit());
    if key.is_empty() || key.contains('/') || key == "__proto__" || positive_integer {
        return Err(Error::type_error(format!(
            "Nested call key {key:?} must be non-empty, without \"/\", not \"__proto__\", and not a positive integer"
        )));
    }
    Ok(())
}
