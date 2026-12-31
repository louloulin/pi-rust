//! One execution of the code mode tool: a first run, or a rerun after a restart that replays the journal. Port of
//! `CodemodeCall` in `codemode/codemode.ts`; the design comment of [`super`] explains the protocol.
//!
//! The TypeScript class is single-threaded: its fields change between awaits only. Here the fields live in one
//! [`State`] behind a mutex that is never held across an await, and every callback of the VM (`on_started`,
//! `on_call`, `on_idle`) is a synchronous function that changes the state and spawns the asynchronous work.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Weak};

use parking_lot::Mutex;
use pi_chord::context::{AbortError, Context};
use pi_codemode::{
    parse_codemode_source, to_codemode_identifier, AbortSignal, CallTarget, CodemodeDeclaredGlobal,
    CodemodeDeclaredTool, CodemodeErrorKind, CodemodeHostCall, CodemodeOutcome, CodemodeResult,
    CodemodeRun, CodemodeRunOptions,
};
use serde_json::{json, Map, Value};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

use super::describe::{namespace_of, sample_of};
use super::docs::{
    codemode_journal_doc, codemode_run_doc, codemode_store_doc, CodemodeNestedCall,
    CodemodeToolDetails, DeclaredTool, JournalEntry, JournalGlobal, JournalState, RunState, Start,
    StartGlobal, StartNamespace, StoreState, CODEMODE_MODULE_VERSION,
};
use super::models::{
    catalog_call, model_call_tool, CATALOG_GLOBALS, CODEMODE_INTERNAL_PREFIX, GENERATE_IMAGES_TOOL,
    MODEL_CALLS,
};
use super::output::{format_result, FormatOptions, Limits, OutputFile, DEFAULT_MAX_OUTPUT_TOKENS};
use super::{CodemodeToolOptions, EnvHandle};
use crate::env::{ExecutionEnv as FileEnv, FileContent};
use crate::error::{Error, Result};
use crate::harness::docs::{from_object, read_doc, to_object, update_doc};
use crate::harness::tool::{nested_call_doc, ExecuteToolOptions, ToolTaskInput};
use crate::harness::{NestedToolExecutionResult, ToolExecutionApi, ToolExecutionResult};
use crate::ids::TaskId;
use crate::search::{rank_documents, SearchDocument};
use crate::types::JsonObject;

/// Outputs bounded by the script's own token budget; the Harness's limits only stop a runaway.
pub(super) const OUTPUT_LIMITS: Limits = Limits {
    max_bytes: 4 * 1024 * 1024,
    max_lines: 100_000,
};

/// Globals for finding tools, answered from the start data, so a replay sees what the first run saw.
const DISCOVERY_GLOBALS: [&str; 3] = ["searchTools", "describeTool", "describeNamespace"];
const DEFAULT_SEARCH_LIMIT: u64 = 8;

const ARGS_PREVIEW_CHARS: usize = 200;
const ERROR_PREVIEW_CHARS: usize = 500;

fn cut(text: &str, max: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() > max {
        format!("{}...", String::from_utf16_lossy(&units[..max - 3]))
    } else {
        text.to_owned()
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn error_result(message: impl Into<String>) -> ToolExecutionResult {
    ToolExecutionResult {
        output: Some(vec![json!({"type": "text", "text": message.into()})]),
        is_error: Some(true),
        ..Default::default()
    }
}

/// A result as `pi.codemode.run` stores it.
fn result_to_value(result: &ToolExecutionResult) -> Value {
    json!({
        "output": result.output.clone().unwrap_or_default(),
        "isError": result.is_error.unwrap_or(false),
        "details": result.details.clone().unwrap_or(Value::Null),
    })
}

fn result_from_value(value: &Value) -> ToolExecutionResult {
    ToolExecutionResult {
        output: value.get("output").and_then(Value::as_array).cloned(),
        is_error: value.get("isError").and_then(Value::as_bool),
        details: value
            .get("details")
            .filter(|details| !details.is_null())
            .cloned(),
        ..Default::default()
    }
}

fn outcome_to_json(outcome: &CodemodeOutcome) -> Value {
    match outcome {
        CodemodeOutcome::Ok(None) => json!({"ok": true}),
        CodemodeOutcome::Ok(Some(value)) => json!({"ok": true, "value": value}),
        CodemodeOutcome::Err {
            message,
            properties: None,
        } => json!({"ok": false, "message": message}),
        CodemodeOutcome::Err {
            message,
            properties: Some(properties),
        } => {
            json!({"ok": false, "message": message, "properties": properties})
        }
    }
}

fn outcome_from_json(value: &Value) -> CodemodeOutcome {
    if value.get("ok").and_then(Value::as_bool) == Some(true) {
        CodemodeOutcome::Ok(value.get("value").cloned())
    } else {
        CodemodeOutcome::Err {
            message: value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            properties: value.get("properties").cloned(),
        }
    }
}

/// What a script gets for a nested call, as in the coding agent. A tool with a schema resolves with its value, also on
/// an error result that carries one (`bash`'s `{ output, exitCode }` for a nonzero exit); a schema-less tool resolves
/// with its text output, images left out, as its declaration says. Any other error rejects, with its text: a
/// schema-less tool's output, else its error diagnostics.
fn outcome_of(name: &str, structured: bool, result: &NestedToolExecutionResult) -> CodemodeOutcome {
    let value: Option<Value> = if structured {
        result.structured_output.clone()
    } else {
        Some(Value::String(text_of(result.structured_output.as_ref())))
    };
    if !result.is_error || (structured && value.is_some()) {
        return CodemodeOutcome::Ok(value);
    }
    let message = if structured {
        String::new()
    } else {
        value
            .as_ref()
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let diagnostics = result
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == "error")
        .map(|diagnostic| diagnostic.message.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let message = if !message.is_empty() {
        message
    } else if !diagnostics.is_empty() {
        diagnostics
    } else {
        format!("Tool {name} failed")
    };
    CodemodeOutcome::Err {
        message,
        properties: value.map(|value| json!({"structuredOutput": value})),
    }
}

/// The text of a schema-less tool's collapsed output: a string, one image, or an array of text and image blocks.
fn text_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter(|item| item.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A script's call of `models.classify()` or `models.generateImages()` as the call of its internal tool.
fn as_tool_call(call: CodemodeHostCall) -> CodemodeHostCall {
    let tool = if call.target == CallTarget::Global {
        model_call_tool(&call.name)
    } else {
        None
    };
    let Some(tool) = tool else {
        return call;
    };
    let list: &[Value] = match &call.args {
        Some(Value::Array(items)) => items,
        _ => &[],
    };
    let model = list.first().cloned().unwrap_or(Value::Null);
    let context = list.get(1).cloned().unwrap_or(Value::Null);
    CodemodeHostCall {
        id: call.id,
        target: CallTarget::Tool,
        name: tool.to_owned(),
        args: Some(json!({"model": model, "context": context})),
    }
}

/// Image blocks in a `models.generateImages()` result.
fn count_images(value: Option<&Value>) -> usize {
    value
        .and_then(|value| value.get("output"))
        .and_then(Value::as_array)
        .map_or(0, |output| {
            output
                .iter()
                .filter(|item| item.get("type").and_then(Value::as_str) == Some("image"))
                .count()
        })
}

fn describe(call: &CodemodeHostCall) -> String {
    format!(
        "{}{}({})",
        if call.target == CallTarget::Tool {
            "tools."
        } else {
            ""
        },
        call.name,
        call.args.as_ref().map(Value::to_string).unwrap_or_default()
    )
}

/// Structural JSON equality; key order does not matter, and `1` equals `1.0`.
fn same_json(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_i64(), y.as_i64()) {
            (Some(x), Some(y)) => x == y,
            _ => x.as_f64() == y.as_f64(),
        },
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same_json(x, y))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(key, value)| y.get(key).is_some_and(|other| same_json(value, other)))
        }
        _ => a == b,
    }
}

fn same_optional_json(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => same_json(a, b),
        _ => false,
    }
}

/// A call that finished live and waits for its journal commit.
struct Finished {
    id: u64,
    at: u64,
    outcome: CodemodeOutcome,
    global: Option<JournalGlobal>,
}

#[derive(Default)]
struct State {
    start: Option<Arc<Start>>,
    run: Option<Arc<CodemodeRun>>,
    /// The journal as this attempt found it; replay delivers exactly these.
    replayed: Arc<Vec<JournalEntry>>,
    /// Entries in the journal, replayed and live; the next delivery is `journal_length + 1`.
    journal_length: usize,
    /// Replayed entries delivered so far.
    next_replayed: usize,
    replaying: bool,
    /// Whether an earlier attempt ran this call: its nested call keys may already exist.
    rerun: bool,
    /// Whether live calls may launch; before, they are held (see `release()`).
    released: bool,
    /// The count an earlier attempt recorded after the script's first run.
    first_issued: Option<u64>,
    /// The highest issued count known to be committed: calls up to it may launch.
    durable_issued: u64,
    /// Live calls waiting for their issued count to be committed.
    waiting: Vec<CodemodeHostCall>,
    /// Journal index of each replayed call ID.
    replay_index: HashMap<u64, usize>,
    /// Calls the VM issued so far; its call IDs are 1, 2, ...
    issued: u64,
    /// Replay: results of journaled calls, ready to deliver in journal order.
    ready: HashMap<u64, CodemodeOutcome>,
    /// Replay: calls the journal does not have, admitted once replay is done.
    held: Vec<CodemodeHostCall>,
    /// Live: finished calls waiting for their journal commit.
    queue: Vec<Finished>,
    /// Acknowledged counts to record, by result number (0: the script's first run).
    acks: BTreeMap<u64, u64>,
    committing: bool,
    /// Set once the call decided an outcome other than the script's own (divergence, mismatch) or failed.
    ended: Option<ToolExecutionResult>,
    failure: Option<Error>,
    /// `models.classify()`/`generateImages()` calls in flight.
    model_calls: usize,
    /// Those waiting for a slot.
    model_waiters: VecDeque<oneshot::Sender<()>>,
    /// Images `models.generateImages()` returned, to notice a script that never shows them.
    generated_images: usize,
    /// The script's tool calls for `details`, by VM call ID.
    rows: BTreeMap<u64, CodemodeNestedCall>,
}

impl State {
    fn stopped(&self) -> bool {
        self.ended.is_some()
            || self.failure.is_some()
            || self.run.as_ref().is_some_and(|run| run.finished())
    }
}

/// Releases a model call slot, also when the call is dropped.
struct ModelSlot {
    call: Arc<Call>,
}

impl Drop for ModelSlot {
    fn drop(&mut self) {
        self.call.release_model_slot();
    }
}

pub(super) struct Call {
    options: CodemodeToolOptions,
    api: ToolExecutionApi,
    context: Context,
    controller: AbortSignal,
    /// Cancelled when `execute` returns: waiters give up.
    done: CancellationToken,
    /// Opens once the VM's fingerprint is checked or recorded; nothing is delivered or admitted before.
    gate: watch::Sender<bool>,
    /// Opens once the run is stored, so callbacks that arrive before `start()` returns can wait for it.
    run_ready: watch::Sender<bool>,
    /// Serializes replay deliveries, so concurrent callers cannot reorder them.
    replay_delivery: Mutex<()>,
    state: Mutex<State>,
}

impl Call {
    pub(super) fn new(
        options: CodemodeToolOptions,
        api: ToolExecutionApi,
        context: Context,
    ) -> Arc<Call> {
        Arc::new(Call {
            options,
            api,
            context,
            controller: AbortSignal::new(),
            done: CancellationToken::new(),
            gate: watch::channel(false).0,
            run_ready: watch::channel(false).0,
            replay_delivery: Mutex::new(()),
            state: Mutex::new(State::default()),
        })
    }

    fn stopped(&self) -> bool {
        self.state.lock().stopped()
    }

    fn aborted(&self) -> bool {
        self.context
            .abort_signal()
            .is_some_and(|signal| signal.is_aborted())
    }

    fn throw_if_aborted(&self) -> Result<()> {
        match self.context.abort_signal() {
            Some(signal) if signal.is_aborted() => Err(Error::Aborted(AbortError::new(
                signal.reason().unwrap_or_default(),
            ))),
            _ => Ok(()),
        }
    }

    /// Waits until the gate opens; `false` when the call ended first.
    async fn wait_gate(&self) -> bool {
        let mut receiver = self.gate.subscribe();
        tokio::select! {
            opened = receiver.wait_for(|open| *open) => opened.is_ok(),
            _ = self.done.cancelled() => false,
        }
    }

    async fn wait_run(&self) -> bool {
        let mut receiver = self.run_ready.subscribe();
        tokio::select! {
            ready = receiver.wait_for(|ready| *ready) => ready.is_ok(),
            _ = self.done.cancelled() => false,
        }
    }

    fn fail(&self, error: Error) {
        {
            let mut state = self.state.lock();
            if state.failure.is_some() {
                return;
            }
            state.failure = Some(error.clone());
        }
        self.controller.abort_with_reason(error.to_string());
    }

    pub(super) async fn execute(self: Arc<Self>, source: &str) -> Result<ToolExecutionResult> {
        let _done = self.done.clone().drop_guard();
        let parsed = parse_codemode_source(source).map_err(|error| Error::msg(error.message))?;
        let (code, source_options) = (parsed.code, parsed.options);
        let agent = self.api.agent(&self.context).await?;
        let tools: Vec<DeclaredTool> = agent
            .callable
            .iter()
            .map(|tool| DeclaredTool {
                name: tool.name.clone(),
                js_name: to_codemode_identifier(&tool.name),
                description: sample_of(tool),
                structured: tool.structured_output_schema.is_some(),
                hidden: tool.name.starts_with(CODEMODE_INTERNAL_PREFIX),
            })
            .collect();
        let callable: Vec<_> = agent
            .callable
            .iter()
            .filter(|tool| !tool.name.starts_with(CODEMODE_INTERNAL_PREFIX))
            .collect();
        let model_globals: Vec<String> = if self.options.models.is_some() {
            CATALOG_GLOBALS
                .iter()
                .map(|name| (*name).to_owned())
                .chain(MODEL_CALLS.iter().map(|(name, _)| (*name).to_owned()))
                .collect()
        } else {
            Vec::new()
        };
        let globals: Vec<StartGlobal> = DISCOVERY_GLOBALS
            .iter()
            .map(|name| StartGlobal {
                name: (*name).to_owned(),
                spread: true,
            })
            .chain(
                model_globals
                    .into_iter()
                    .map(|name| StartGlobal { name, spread: true }),
            )
            .chain(self.options.globals.iter().map(|global| StartGlobal {
                name: global.name.clone(),
                spread: global.spread,
            }))
            .collect();
        let mut namespaces: Vec<StartNamespace> = Vec::new();
        for tool in &callable {
            let Some(namespace) = namespace_of(&tool.name, &self.options.namespaces) else {
                continue;
            };
            let index = match namespaces
                .iter()
                .position(|candidate| candidate.name == namespace.name)
            {
                Some(index) => index,
                None => {
                    namespaces.push(StartNamespace {
                        name: namespace.name.clone(),
                        description: namespace.description.clone(),
                        instructions: namespace.instructions.clone(),
                        tools: Vec::new(),
                    });
                    namespaces.len() - 1
                }
            };
            namespaces[index].tools.push(tool.name.clone());
        }
        let now = now_ms();
        let seed = uuid::Uuid::new_v4().as_u128() as u32;
        let max_output_tokens = source_options
            .max_output_tokens
            .unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS);
        let timeout = source_options.timeout_ms;

        enum Found {
            Done(Value),
            Start {
                start: Box<Start>,
                journal: Vec<JournalEntry>,
                first_issued: Option<u64>,
                rerun: bool,
            },
        }
        let (task_id, conversation_id) = (self.api.task_id, self.api.conversation_id);
        let found = self
            .api
            .commit(
                move |tx| async move {
                    let draft = tx.doc(codemode_run_doc(), task_id).await?;
                    let mut run: RunState = from_object(draft.get()?)?;
                    if let Some(result) = &run.result {
                        return Ok(Found::Done(result.clone()));
                    }
                    let rerun = run.start.is_some();
                    if run.start.is_none() {
                        let store: StoreState =
                            read_doc(&tx, codemode_store_doc(), conversation_id).await?;
                        run.start = Some(Start {
                            version: CODEMODE_MODULE_VERSION,
                            started_at: now,
                            seed,
                            fingerprint: None,
                            deadline: timeout.map(|timeout| now + timeout),
                            tools,
                            namespaces,
                            globals,
                            max_output_tokens,
                            store: store.values,
                        });
                        draft.replace(to_object(&run)?)?;
                    }
                    let journal: JournalState =
                        read_doc(&tx, codemode_journal_doc(), task_id).await?;
                    Ok(Found::Start {
                        start: Box::new(run.start.clone().expect("start is set")),
                        journal: journal.entries,
                        first_issued: journal.first_issued,
                        rerun,
                    })
                },
                &self.context,
            )
            .await?;
        let (start, journal, first_issued, rerun) = match found {
            Found::Done(result) => return Ok(result_from_value(&result)),
            Found::Start {
                start,
                journal,
                first_issued,
                rerun,
            } => (*start, journal, first_issued, rerun),
        };
        let start = Arc::new(start);
        {
            let mut state = self.state.lock();
            state.start = Some(start.clone());
            state.replay_index = journal
                .iter()
                .enumerate()
                .map(|(index, entry)| (entry.id, index))
                .collect();
            state.journal_length = journal.len();
            state.replaying = !journal.is_empty();
            state.rerun = rerun;
            state.first_issued = first_issued;
            state.durable_issued = journal
                .iter()
                .map(|entry| entry.issued_after.unwrap_or(0))
                .fold(first_issued.unwrap_or(0), u64::max);
            state.replayed = Arc::new(journal);
        }

        if start.version != CODEMODE_MODULE_VERSION {
            return self
                .decide(error_result(format!(
                    "The script cannot resume: it started under code mode version {}, this is {}.",
                    start.version, CODEMODE_MODULE_VERSION
                )))
                .await;
        }
        let remaining: Option<i64> = start
            .deadline
            .map(|deadline| deadline as i64 - now_ms() as i64);
        if remaining.is_some_and(|remaining| remaining <= 0) {
            return self
                .decide(error_result(
                    "Script timed out: its deadline passed while it was interrupted.",
                ))
                .await;
        }

        let watcher = self.context.abort_signal().cloned().map(|signal| {
            let (controller, done) = (self.controller.clone(), self.done.clone());
            tokio::spawn(async move {
                tokio::select! {
                    _ = signal.wait() => {
                        match signal.reason() {
                            Some(reason) => controller.abort_with_reason(reason.message().to_owned()),
                            None => controller.abort(),
                        }
                    }
                    _ = done.cancelled() => {}
                }
            })
        });
        let outcome = self.run(&code, &start, remaining).await;
        if let Some(watcher) = watcher {
            watcher.abort();
        }
        outcome
    }

    async fn run(
        self: &Arc<Self>,
        code: &str,
        start: &Arc<Start>,
        remaining: Option<i64>,
    ) -> Result<ToolExecutionResult> {
        let weak = Arc::downgrade(self);
        let on_call_weak = weak.clone();
        let mut run_options = CodemodeRunOptions::new(
            start.started_at as f64,
            start.seed,
            Arc::new(move |call| {
                if let Some(call_state) = on_call_weak.upgrade() {
                    call_state.on_call(call);
                }
            }),
        );
        run_options.tools = start
            .tools
            .iter()
            .filter(|tool| !tool.hidden)
            .map(|tool| CodemodeDeclaredTool {
                name: tool.name.clone(),
                js_name: Some(tool.js_name.clone()),
                description: Some(tool.description.clone()),
            })
            .collect();
        run_options.globals = start
            .globals
            .iter()
            .map(|global| CodemodeDeclaredGlobal {
                name: global.name.clone(),
                spread: global.spread,
            })
            .collect();
        run_options.store = start.store.clone();
        run_options.signal = Some(self.controller.clone());
        run_options.timeout =
            remaining.map(|remaining| std::time::Duration::from_millis(remaining as u64));
        let started_weak: Weak<Call> = weak.clone();
        run_options.on_started = Some(Arc::new(move |fingerprint| {
            if let Some(call) = started_weak.upgrade() {
                tokio::spawn(async move { call.check_fingerprint(fingerprint).await });
            }
        }));
        run_options.on_idle = Some(Arc::new(move |seq, issued| {
            if let Some(call) = weak.upgrade() {
                call.on_idle(seq, issued);
            }
        }));
        let run = Arc::new(
            self.options
                .sandbox
                .start(code, run_options)
                .map_err(|error| Error::msg(error.to_string()))?,
        );
        self.state.lock().run = Some(run.clone());
        self.run_ready.send_replace(true);
        if let Some(hook) = &self.options.on_run_started {
            hook(run.clone());
        }
        let result = run.result().await;
        let (failure, ended, rerun, replayed_len, first_issued, replayed) = {
            let state = self.state.lock();
            (
                state.failure.clone(),
                state.ended.clone(),
                state.rerun,
                state.replayed.len(),
                state.first_issued,
                state.replayed.clone(),
            )
        };
        if let Some(failure) = failure {
            return Err(failure);
        }
        if let Some(ended) = ended {
            return Ok(ended);
        }
        self.throw_if_aborted()?;
        // Aborted, but not by this call: the host closed the sandbox, for example while shutting down before closing the
        // Harness. That decides nothing about the script: store nothing and end with this invocation, so a later attempt
        // replays it.
        if let Err(error) = &result.outcome {
            if error.kind == CodemodeErrorKind::Aborted && !self.controller.is_aborted() {
                if let Some(signal) = self.context.abort_signal() {
                    signal.wait().await;
                }
                self.throw_if_aborted()?;
                return Err(Error::msg(
                    "The code mode sandbox was closed while the script ran",
                ));
            }
        }
        // A replay that ends where the live run went on is a divergence (design section 4.3).
        // Within the replayed part, the first run included: a rerun without journal entries replays that much too.
        if let Some(during) = result.during {
            if rerun && during.seq as usize <= replayed_len {
                // The live run went on: it acknowledged that result, or it made a call that later results answer, which
                // the replay never made.
                let acknowledged = if during.seq == 0 {
                    replayed_len > 0 || first_issued.is_some()
                } else {
                    replayed[during.seq as usize - 1].issued_after.is_some()
                };
                let continued = acknowledged
                    || replayed[during.seq as usize..]
                        .iter()
                        .any(|entry| entry.id > during.issued);
                if continued {
                    return self
                        .decide(error_result(format!(
                            "The script took a different path when resumed after a restart: it ended after result {}, where it went on before.",
                            during.seq
                        )))
                        .await;
                }
            }
        }
        self.complete(&result).await
    }

    /// Store an outcome the call decided, and return it with the call's details.
    async fn decide(&self, decided: ToolExecutionResult) -> Result<ToolExecutionResult> {
        let mut result = decided;
        result.details = Some(serde_json::to_value(self.details())?);
        let stored = result_to_value(&result);
        let task_id = self.api.task_id;
        self.api
            .commit(
                move |tx| async move {
                    update_doc::<RunState, _>(&tx, codemode_run_doc(), task_id, |run| {
                        if run.result.is_none() {
                            run.result = Some(stored);
                        }
                    })
                    .await
                },
                &self.context,
            )
            .await?;
        Ok(result)
    }

    /// End the call with `message`: store it as the outcome, then stop the VM with an error the script cannot catch.
    fn diverge(self: &Arc<Self>, message: String) {
        let result = error_result(format!(
            "The script took a different path when resumed after a restart: {message}"
        ));
        {
            let mut state = self.state.lock();
            if state.ended.is_some() || state.failure.is_some() {
                return;
            }
            state.ended = Some(result.clone());
        }
        let call = self.clone();
        tokio::spawn(async move {
            match call.decide(result).await {
                Ok(_) => call.controller.abort_with_reason(message),
                Err(error) => call.fail(error),
            }
        });
    }

    /// The script's own outcome, stored with its store writes in one transaction.
    async fn complete(self: &Arc<Self>, result: &CodemodeResult) -> Result<ToolExecutionResult> {
        let details = self.details();
        let (start, generated_images) = {
            let state = self.state.lock();
            (
                state.start.clone().expect("start is set"),
                state.generated_images,
            )
        };
        let options = FormatOptions {
            generated_images,
            wall_ms: now_ms().saturating_sub(start.started_at),
            max_output_tokens: start.max_output_tokens,
            calls: details
                .calls
                .iter()
                .map(|call| (call.name.clone(), call.status.clone()))
                .collect(),
            limits: OUTPUT_LIMITS,
            write: self.output_files(),
        };
        let (content, full_output_path) = format_result(result, &options).await;
        let mut details = details;
        details.full_output_path = full_output_path;
        let tool = ToolExecutionResult {
            output: Some(content),
            is_error: Some(!result.is_ok()),
            details: Some(serde_json::to_value(&details)?),
            ..Default::default()
        };
        let writes = result.store_writes().cloned();
        let stored = result_to_value(&tool);
        let (task_id, conversation_id) = (self.api.task_id, self.api.conversation_id);
        self.api
            .commit(
                move |tx| async move {
                    let draft = tx.doc(codemode_run_doc(), task_id).await?;
                    let mut run: RunState = from_object(draft.get()?)?;
                    if let Some(existing) = &run.result {
                        return Ok(result_from_value(existing));
                    }
                    run.result = Some(stored);
                    if let Some(writes) =
                        writes.filter(|writes| !writes.set.is_empty() || !writes.delete.is_empty())
                    {
                        update_doc::<StoreState, _>(
                            &tx,
                            codemode_store_doc(),
                            conversation_id,
                            |store| {
                                for key in &writes.delete {
                                    store.values.remove(key);
                                }
                                for (key, value) in &writes.set {
                                    store.values.insert(key.clone(), value.clone());
                                }
                            },
                        )
                        .await?;
                    }
                    draft.replace(to_object(&run)?)?;
                    Ok(tool)
                },
                &self.context,
            )
            .await
    }

    fn env(&self) -> Option<Arc<dyn FileEnv>> {
        self.api
            .env
            .as_ref()
            .and_then(|env| env.as_any().downcast_ref::<EnvHandle>())
            .map(|handle| handle.0.clone())
    }

    /// Writes the result's files under fixed names into the run's output directory, so a rerun overwrites them.
    fn output_files(self: &Arc<Self>) -> OutputFile {
        let call = self.clone();
        let directory: Arc<tokio::sync::OnceCell<String>> = Arc::new(tokio::sync::OnceCell::new());
        Arc::new(move |name, data| {
            let call = call.clone();
            let directory = directory.clone();
            Box::pin(async move {
                let Some(env) = call.env() else {
                    return Err("no execution environment".to_owned());
                };
                let dir = directory
                    .get_or_try_init(|| call.output_dir(env.clone()))
                    .await?;
                let path = format!("{dir}/{name}");
                env.write_file(&path, FileContent::Bytes(data), &call.context)
                    .await
                    .map_err(|error| error.message)?;
                Ok(path)
            })
        })
    }

    /// The run's output directory: the recorded one, else a new temp directory, recorded before any file is written.
    async fn output_dir(&self, env: Arc<dyn FileEnv>) -> std::result::Result<String, String> {
        let task_id = self.api.task_id;
        let recorded = self
            .api
            .commit(
                move |tx| async move {
                    Ok(read_doc::<RunState>(&tx, codemode_run_doc(), task_id)
                        .await?
                        .output_dir)
                },
                &self.context,
            )
            .await
            .map_err(|error| error.to_string())?;
        if let Some(recorded) = recorded {
            return Ok(recorded);
        }
        let created = env
            .create_temp_dir(Some("pi-codemode-"), &self.context)
            .await
            .map_err(|error| error.message)?;
        self.api
            .commit(
                move |tx| async move {
                    update_doc::<RunState, _>(&tx, codemode_run_doc(), task_id, |run| {
                        run.output_dir.get_or_insert(created).clone()
                    })
                    .await
                },
                &self.context,
            )
            .await
            .map_err(|error| error.to_string())
    }

    async fn check_fingerprint(self: Arc<Self>, fingerprint: String) {
        if !self.wait_run().await {
            return;
        }
        let start = self.state.lock().start.clone().expect("start is set");
        if let Some(recorded) = &start.fingerprint {
            if *recorded != fingerprint {
                let result = error_result(format!(
                    "The script cannot resume: the sandbox changed since it started ({recorded} -> {fingerprint})."
                ));
                self.state.lock().ended = Some(result.clone());
                if let Err(error) = self.decide(result).await {
                    self.fail(error);
                }
                self.controller
                    .abort_with_reason("Sandbox fingerprint changed");
                return;
            }
        } else {
            let task_id = self.api.task_id;
            let committed = self
                .api
                .commit(
                    move |tx| async move {
                        update_doc::<RunState, _>(&tx, codemode_run_doc(), task_id, |run| {
                            if let Some(start) = &mut run.start {
                                start.fingerprint = Some(fingerprint);
                            }
                        })
                        .await
                    },
                    &self.context,
                )
                .await;
            if let Err(error) = committed {
                self.fail(error);
                return;
            }
        }
        self.gate.send_replace(true);
        // Nothing was delivered before the gate: start now. A rerun without a journal releases its calls at the script's
        // first acknowledgment instead.
        let (replaying, rerun) = {
            let state = self.state.lock();
            (state.replaying, state.rerun)
        };
        if replaying {
            self.deliver_replayed();
        } else if !rerun {
            self.release().await;
        }
    }

    fn on_call(self: &Arc<Self>, made: CodemodeHostCall) {
        if self.stopped() {
            return;
        }
        let call = as_tool_call(made);
        if call.target == CallTarget::Tool {
            self.started(&call);
        }
        enum Route {
            Held,
            Waiting,
            Replayed(Box<JournalEntry>),
        }
        let route = {
            let mut state = self.state.lock();
            state.issued = state.issued.max(call.id);
            let index = if state.replaying {
                state.replay_index.get(&call.id).copied()
            } else {
                None
            };
            match index {
                None if state.released => {
                    state.waiting.push(call.clone());
                    Route::Waiting
                }
                None => {
                    state.held.push(call.clone());
                    Route::Held
                }
                Some(index) => Route::Replayed(Box::new(state.replayed[index].clone())),
            }
        };
        let entry = match route {
            Route::Held => return,
            Route::Waiting => {
                self.launch_covered();
                return;
            }
            Route::Replayed(entry) => *entry,
        };
        if let Some(global) = &entry.global {
            if call.target != CallTarget::Global
                || call.name != global.name
                || !same_optional_json(call.args.as_ref(), global.args.as_ref())
            {
                self.diverge(format!(
                    "call {} is {}, but was a call to {}",
                    call.id,
                    describe(&call),
                    global.name
                ));
                return;
            }
            self.state
                .lock()
                .ready
                .insert(call.id, outcome_from_json(&global.outcome));
            let this = self.clone();
            tokio::spawn(async move {
                if this.wait_gate().await {
                    this.deliver_replayed();
                }
            });
            return;
        }
        if call.target != CallTarget::Tool {
            self.diverge(format!(
                "call {} is {}, but was a tool call",
                call.id,
                describe(&call)
            ));
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            if !this.wait_gate().await {
                return;
            }
            match this.call_tool(&call).await {
                Ok(outcome) => {
                    this.state.lock().ready.insert(call.id, outcome);
                    this.deliver_replayed();
                }
                Err(error) => {
                    if this.stopped() {
                        return;
                    }
                    if this.aborted() {
                        this.fail(error);
                    } else {
                        // The key names another tool or other arguments.
                        this.diverge(format!("call {} is {}: {error}", call.id, describe(&call)));
                    }
                }
            }
        });
    }

    /// Replay: deliver journaled results in journal order, each once the VM has issued its call.
    fn deliver_replayed(self: &Arc<Self>) {
        let _ordered = self.replay_delivery.lock();
        loop {
            let (run, seq, entry, outcome) = {
                let mut state = self.state.lock();
                if state.next_replayed >= state.replayed.len() || state.stopped() {
                    return;
                }
                let entry = state.replayed[state.next_replayed].clone();
                if entry.id > state.issued || !state.ready.contains_key(&entry.id) {
                    return;
                }
                let Some(run) = state.run.clone() else {
                    return;
                };
                let outcome = state.ready.remove(&entry.id).expect("checked above");
                state.next_replayed += 1;
                (run, state.next_replayed, entry, outcome)
            };
            self.deliver(&run, seq as u64, entry.at, entry.id, outcome);
        }
    }

    fn deliver(&self, run: &CodemodeRun, seq: u64, at: u64, id: u64, outcome: CodemodeOutcome) {
        if let Err(error) = run.deliver(seq, at as f64, id, outcome) {
            if !self.stopped() {
                self.fail(Error::msg(error.to_string()));
            }
        }
    }

    fn on_idle(self: &Arc<Self>, seq: u64, issued: u64) {
        enum Next {
            Nothing,
            Pump,
            Release,
            Live,
            Diverge(String),
        }
        let next = {
            let mut state = self.state.lock();
            if state.stopped() {
                return;
            }
            // A count an earlier attempt recorded must match; a missing one is recorded now.
            let mut divergence = None;
            if state.rerun && seq as usize <= state.replayed.len() {
                let recorded = if seq == 0 {
                    state.first_issued
                } else {
                    state.replayed[seq as usize - 1].issued_after
                };
                if let Some(recorded) = recorded.filter(|recorded| *recorded != issued) {
                    divergence = Some(if seq == 0 {
                        format!("its first run made {issued} calls, where it had made {recorded}")
                    } else {
                        format!("after result {seq} it had made {issued} calls, where it had made {recorded}")
                    });
                }
            }
            if let Some(message) = divergence {
                Next::Diverge(message)
            } else {
                state.acks.insert(seq, issued);
                if !state.replaying {
                    // A rerun without a journal: every call an earlier attempt could have admitted is made by now.
                    if seq == 0 && state.rerun {
                        Next::Release
                    } else if seq as usize == state.journal_length {
                        // Committed at once when the script has processed everything delivered: calls it made wait for
                        // it, and a script waiting on a long call is where a restart usually finds it. Otherwise with
                        // the next commit; the VM catches up without waiting on anything.
                        Next::Pump
                    } else {
                        Next::Nothing
                    }
                } else if seq as usize != state.next_replayed {
                    // Not caught up: the VM has not processed everything delivered.
                    Next::Nothing
                } else if let Some(next) = state.replayed.get(seq as usize).cloned() {
                    if next.id > issued {
                        Next::Diverge(format!(
                            "it waits without making call {}, which it made before",
                            next.id
                        ))
                    } else {
                        Next::Nothing
                    }
                } else {
                    // The last replayed result is acknowledged: continue live, admitting the calls the journal did not
                    // have once their count is committed.
                    state.replaying = false;
                    Next::Live
                }
            }
        };
        match next {
            Next::Nothing => {}
            Next::Pump => self.spawn_pump(),
            Next::Release => self.spawn_release(),
            Next::Live => {
                self.spawn_pump();
                self.spawn_release();
            }
            Next::Diverge(message) => self.diverge(message),
        }
    }

    fn spawn_pump(self: &Arc<Self>) {
        let this = self.clone();
        tokio::spawn(async move { this.pump().await });
    }

    fn spawn_release(self: &Arc<Self>) {
        let this = self.clone();
        tokio::spawn(async move { this.release().await });
    }

    /// Let the held calls launch, and later live calls, each once its issued count is committed. On a rerun, an earlier
    /// attempt may have admitted some of them under their keys, as other calls: when the replay releases (idle after the
    /// last journaled result, or after its first run without a journal) its counts matched every recorded one, so it has
    /// made every call an earlier attempt could have admitted. All held calls are checked first, whatever their target,
    /// and a divergence launches none. Calls made after this are new.
    async fn release(self: &Arc<Self>) {
        if !self.wait_gate().await {
            return;
        }
        let (calls, rerun) = {
            let mut state = self.state.lock();
            if state.stopped() || state.released {
                return;
            }
            (std::mem::take(&mut state.held), state.rerun)
        };
        if rerun {
            for call in &calls {
                let other = match self.earlier(call).await {
                    Ok(other) => other,
                    Err(error) => {
                        self.fail(error);
                        return;
                    }
                };
                if self.stopped() {
                    return;
                }
                if let Some(other) = other {
                    self.diverge(format!(
                        "call {} is {}, but was {other}",
                        call.id,
                        describe(call)
                    ));
                    return;
                }
            }
        }
        {
            let mut state = self.state.lock();
            state.released = true;
            state.waiting.extend(calls);
            let held = std::mem::take(&mut state.held);
            state.waiting.extend(held);
        }
        self.launch_covered();
    }

    /// Launch the waiting calls whose issued count is committed.
    fn launch_covered(self: &Arc<Self>) {
        let covered = {
            let mut state = self.state.lock();
            if !state.released || state.stopped() {
                return;
            }
            let durable = state.durable_issued;
            let (covered, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut state.waiting)
                .into_iter()
                .partition(|call| call.id <= durable);
            state.waiting = rest;
            covered
        };
        for call in covered {
            self.launch(call);
        }
    }

    /// The call an earlier attempt made under this call's key, when it is another one: another target, tool, or arguments.
    async fn earlier(&self, call: &CodemodeHostCall) -> Result<Option<String>> {
        let runtime = self.api.runtime();
        let key = format!("c{}", call.id);
        let snapshot = runtime
            .snapshot_family(nested_call_doc(), self.api.task_id, &key, &self.context)
            .await?;
        let Some(task_id) = snapshot
            .and_then(|state| state.get("taskId").and_then(Value::as_u64))
            .map(TaskId)
        else {
            return Ok(None);
        };
        let Some(record) = runtime.get_task(task_id, &self.context).await? else {
            return Ok(None);
        };
        let ToolTaskInput::Nested { call: made, .. } = serde_json::from_value(record.input)? else {
            return Ok(None);
        };
        let name = made.get("name").and_then(Value::as_str).unwrap_or("");
        let arguments = made.get("arguments").cloned().unwrap_or(Value::Null);
        let wanted = call.args.clone().unwrap_or_else(|| json!({}));
        if call.target == CallTarget::Tool && name == call.name && same_json(&arguments, &wanted) {
            return Ok(None);
        }
        Ok(Some(format!("tools.{name}({arguments})")))
    }

    /// Run one live call and journal its result.
    fn launch(self: &Arc<Self>, call: CodemodeHostCall) {
        if self.stopped() {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            let running: Result<(CodemodeOutcome, Option<JournalGlobal>)> =
                if call.target == CallTarget::Tool {
                    this.call_tool(&call).await.map(|outcome| (outcome, None))
                } else {
                    this.call_global(&call).await.map(|outcome| {
                        let global = JournalGlobal {
                            name: call.name.clone(),
                            args: call.args.clone(),
                            outcome: outcome_to_json(&outcome),
                        };
                        (outcome, Some(global))
                    })
                };
            match running {
                Ok((outcome, global)) => {
                    this.state.lock().queue.push(Finished {
                        id: call.id,
                        at: now_ms(),
                        outcome,
                        global,
                    });
                    this.pump().await;
                }
                Err(error) => {
                    // Stopped meanwhile: the outcome is decided, or a waiting model call gave up.
                    if this.stopped() {
                        return;
                    }
                    if this.aborted() {
                        this.fail(error);
                    } else {
                        // A key an earlier attempt admitted with another tool or other arguments: this attempt took
                        // another path.
                        this.diverge(format!("call {} is {}: {error}", call.id, describe(&call)));
                    }
                }
            }
        });
    }

    async fn call_tool(self: &Arc<Self>, call: &CodemodeHostCall) -> Result<CodemodeOutcome> {
        // Passed as the script gave them; an object is required to call a tool.
        let args: JsonObject = match &call.args {
            None => Map::new(),
            Some(Value::Object(args)) => args.clone(),
            Some(_) => {
                return Ok(CodemodeOutcome::Err {
                    message: format!("Tool {} expects an object as its argument", call.name),
                    properties: None,
                });
            }
        };
        let slot = if call.name.starts_with(CODEMODE_INTERNAL_PREFIX) {
            let slot = self.model_slot().await;
            // The call may have stopped while this one waited: a finished script admits no new paid call.
            if self.stopped() {
                return Err(Error::msg("The script has ended"));
            }
            Some(slot)
        } else {
            None
        };
        let result = self
            .api
            .execute_tool(
                &call.name,
                args,
                &self.context,
                ExecuteToolOptions {
                    key: Some(format!("c{}", call.id)),
                    progress: None,
                },
            )
            .await;
        drop(slot);
        let result = result?;
        let structured = {
            let mut state = self.state.lock();
            if call.name == GENERATE_IMAGES_TOOL {
                state.generated_images += count_images(result.structured_output.as_ref());
            }
            state
                .start
                .as_ref()
                .and_then(|start| start.tools.iter().find(|tool| tool.name == call.name))
                .is_some_and(|tool| tool.structured)
        };
        let outcome = outcome_of(&call.name, structured, &result);
        self.finish_row(call.id, &outcome, &result);
        Ok(outcome)
    }

    /// The script made a tool call: its row appears, running, also while it waits to launch.
    fn started(&self, call: &CodemodeHostCall) {
        let mut state = self.state.lock();
        if state.rows.contains_key(&call.id) {
            return;
        }
        let args = call.args.as_ref().map(Value::to_string).unwrap_or_default();
        let name = call
            .name
            .strip_prefix(CODEMODE_INTERNAL_PREFIX)
            .unwrap_or(&call.name)
            .to_owned();
        state.rows.insert(
            call.id,
            CodemodeNestedCall {
                id: call.id,
                name,
                args: cut(&args, ARGS_PREVIEW_CHARS),
                status: "running".to_owned(),
                duration_ms: None,
                error: None,
            },
        );
    }

    /// The call ended: an error result is an error row, also when the script got its value (bash's nonzero exit).
    fn finish_row(&self, id: u64, outcome: &CodemodeOutcome, result: &NestedToolExecutionResult) {
        let mut state = self.state.lock();
        let Some(row) = state.rows.get_mut(&id) else {
            return;
        };
        row.status = (if result.is_error { "error" } else { "ok" }).to_owned();
        if let Some(duration) = result.duration_ms {
            row.duration_ms = Some(duration);
        }
        let error = match outcome {
            CodemodeOutcome::Err { message, .. } => message.clone(),
            CodemodeOutcome::Ok(_) => result
                .diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.severity == "error")
                .map(|diagnostic| diagnostic.message.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        };
        if result.is_error && !error.is_empty() {
            row.error = Some(cut(&error, ERROR_PREVIEW_CHARS));
        }
    }

    /// The rows in call order; calls still running when the script ended were cancelled.
    fn details(&self) -> CodemodeToolDetails {
        let state = self.state.lock();
        let calls = state
            .rows
            .values()
            .map(|row| {
                let mut row = row.clone();
                if row.status == "running" {
                    row.status = "cancelled".to_owned();
                }
                row
            })
            .collect();
        CodemodeToolDetails {
            calls,
            full_output_path: None,
        }
    }

    async fn call_global(self: &Arc<Self>, call: &CodemodeHostCall) -> Result<CodemodeOutcome> {
        let discovery = DISCOVERY_GLOBALS.contains(&call.name.as_str());
        let catalog = CATALOG_GLOBALS.contains(&call.name.as_str());
        let global = if discovery || catalog {
            None
        } else {
            self.options
                .globals
                .iter()
                .find(|candidate| candidate.name == call.name)
        };
        if !discovery && !catalog && global.is_none() {
            return Ok(CodemodeOutcome::Err {
                message: format!("Unknown global {}", call.name),
                properties: None,
            });
        }
        let value: Result<Option<Value>> = if discovery {
            self.discover(call)
        } else if catalog {
            match &self.options.models {
                Some(models) => {
                    catalog_call(
                        &call.name,
                        call.args.as_ref(),
                        models.as_ref(),
                        &self.context,
                    )
                    .await
                }
                None => Err(Error::msg(format!("Unknown global {}", call.name))),
            }
        } else {
            (global.expect("checked above").execute)(
                call.args.clone(),
                self.api.clone(),
                self.context.clone(),
            )
            .await
        };
        match value {
            // `None` stays undefined: the journal omits the value, and a replay resolves with undefined again.
            Ok(value) => Ok(CodemodeOutcome::Ok(value)),
            Err(error) => {
                if self.aborted() {
                    return Err(error);
                }
                Ok(CodemodeOutcome::Err {
                    message: error.to_string(),
                    properties: None,
                })
            }
        }
    }

    async fn model_slot(self: &Arc<Self>) -> ModelSlot {
        let waiting = {
            let mut state = self.state.lock();
            if state.model_calls >= super::models::MAX_CONCURRENT_MODEL_CALLS {
                let (sender, receiver) = oneshot::channel();
                state.model_waiters.push_back(sender);
                Some(receiver)
            } else {
                state.model_calls += 1;
                None
            }
        };
        if let Some(receiver) = waiting {
            // The releasing call hands its slot over, so the count stays as it is.
            let _ = receiver.await;
        }
        ModelSlot { call: self.clone() }
    }

    fn release_model_slot(&self) {
        let mut state = self.state.lock();
        while let Some(waiter) = state.model_waiters.pop_front() {
            if waiter.send(()).is_ok() {
                return;
            }
        }
        state.model_calls = state.model_calls.saturating_sub(1);
    }

    /// `searchTools()`, `describeTool()`, `describeNamespace()`: answered from the start data.
    fn discover(&self, call: &CodemodeHostCall) -> Result<Option<Value>> {
        let start = self.state.lock().start.clone().expect("start is set");
        let args: &[Value] = match &call.args {
            Some(Value::Array(items)) => items,
            _ => &[],
        };
        let namespaces = &start.namespaces;
        let tools: Vec<&DeclaredTool> = start.tools.iter().filter(|tool| !tool.hidden).collect();
        let namespace_of_tool = |name: &str| {
            namespaces
                .iter()
                .find(|namespace| namespace.tools.iter().any(|tool| tool == name))
        };
        let matches_namespace = |namespace: &StartNamespace, query: &str| {
            namespace.name == query
                || to_codemode_identifier(&namespace.name) == to_codemode_identifier(query)
        };
        if call.name == "describeTool" {
            let Some(Value::String(name)) = args.first() else {
                return Err(Error::msg("describeTool() expects a tool name"));
            };
            return Ok(tools
                .iter()
                .find(|tool| tool.name == *name || tool.js_name == *name)
                .map(|tool| Value::String(tool.description.clone())));
        }
        if call.name == "describeNamespace" {
            let Some(Value::String(name)) = args.first() else {
                return Err(Error::msg("describeNamespace() expects a namespace name"));
            };
            let Some(namespace) = namespaces
                .iter()
                .find(|candidate| matches_namespace(candidate, name))
            else {
                return Ok(None);
            };
            let mut described = Map::new();
            described.insert("name".into(), json!(namespace.name));
            if let Some(description) = &namespace.description {
                described.insert("description".into(), json!(description));
            }
            if let Some(instructions) = &namespace.instructions {
                described.insert("instructions".into(), json!(instructions));
            }
            described.insert(
                "tools".into(),
                json!(namespace
                    .tools
                    .iter()
                    .map(|tool| to_codemode_identifier(tool))
                    .collect::<Vec<_>>()),
            );
            return Ok(Some(Value::Object(described)));
        }
        let Some(Value::String(query)) = args.first() else {
            return Err(Error::msg("searchTools() expects a query string"));
        };
        let search_options = args.get(1).and_then(Value::as_object);
        let limit = match search_options.and_then(|options| options.get("limit")) {
            None | Some(Value::Null) => DEFAULT_SEARCH_LIMIT,
            Some(Value::Number(number)) => match number.as_f64() {
                Some(limit) if limit.fract() == 0.0 && limit > 0.0 => limit as u64,
                _ => return Err(Error::msg("searchTools() limit must be a positive integer")),
            },
            Some(_) => return Err(Error::msg("searchTools() limit must be a positive integer")),
        };
        let namespace_filter = match search_options.and_then(|options| options.get("namespace")) {
            None | Some(Value::Null) => None,
            Some(Value::String(namespace)) => Some(namespace.as_str()),
            Some(_) => return Err(Error::msg("searchTools() namespace must be a string")),
        };
        let documents: Vec<SearchDocument> = tools
            .iter()
            .filter_map(|tool| {
                let own = namespace_of_tool(&tool.name);
                if let Some(filter) = namespace_filter {
                    if own.is_none_or(|own| !matches_namespace(own, filter)) {
                        return None;
                    }
                }
                let text = [
                    tool.name.clone(),
                    tool.name.replace('_', " "),
                    tool.description.clone(),
                    own.map(|own| own.name.clone()).unwrap_or_default(),
                    own.and_then(|own| own.description.clone())
                        .unwrap_or_default(),
                ];
                Some(SearchDocument {
                    name: tool.name.clone(),
                    text: text.join(" "),
                })
            })
            .collect();
        let found = rank_documents(query, &documents, limit as usize)
            .into_iter()
            .filter_map(|name| tools.iter().find(|candidate| candidate.name == name))
            .map(|tool| json!({"name": tool.js_name, "description": tool.description}))
            .collect();
        Ok(Some(Value::Array(found)))
    }

    /// Journal finished calls and acknowledged counts in one commit, then deliver the calls and launch the calls the
    /// counts cover; one commit in flight at a time, so what arrives meanwhile goes into the next.
    async fn pump(self: Arc<Self>) {
        loop {
            let (batch, acks) = {
                let mut state = self.state.lock();
                if state.committing
                    || state.stopped()
                    || (state.queue.is_empty() && state.acks.is_empty())
                {
                    return;
                }
                state.committing = true;
                (
                    std::mem::take(&mut state.queue),
                    std::mem::take(&mut state.acks),
                )
            };
            let entries: Vec<JournalEntry> = batch
                .iter()
                .map(|item| JournalEntry {
                    id: item.id,
                    at: item.at,
                    issued_after: None,
                    global: item.global.clone(),
                })
                .collect();
            let recorded = acks.clone();
            let task_id = self.api.task_id;
            let committed = self
                .api
                .commit(
                    move |tx| async move {
                        update_doc::<JournalState, _>(
                            &tx,
                            codemode_journal_doc(),
                            task_id,
                            |journal| {
                                for (seq, issued) in &recorded {
                                    if *seq == 0 {
                                        journal.first_issued.get_or_insert(*issued);
                                    } else if let Some(entry) =
                                        journal.entries.get_mut(*seq as usize - 1)
                                    {
                                        entry.issued_after.get_or_insert(*issued);
                                    }
                                }
                                journal.entries.extend(entries);
                            },
                        )
                        .await
                    },
                    &self.context,
                )
                .await;
            if let Err(error) = committed {
                self.fail(error);
                return;
            }
            let deliveries = {
                let mut state = self.state.lock();
                state.durable_issued = acks.values().copied().fold(state.durable_issued, u64::max);
                let run = state.run.clone();
                let mut deliveries = Vec::new();
                for item in batch {
                    state.journal_length += 1;
                    if let Some(run) = &run {
                        if !run.finished() {
                            deliveries.push((run.clone(), state.journal_length as u64, item));
                        }
                    }
                }
                deliveries
            };
            for (run, seq, item) in deliveries {
                self.deliver(&run, seq, item.at, item.id, item.outcome);
            }
            self.launch_covered();
            self.state.lock().committing = false;
        }
    }
}
