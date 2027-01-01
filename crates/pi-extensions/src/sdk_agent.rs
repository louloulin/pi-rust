//! The `pi-agent-core` `Agent` bridge.
//!
//! Upstream extensions that spawn a nested agent import the class itself:
//!
//! ```ts
//! import { Agent } from "@earendil-works/pi-agent-core";
//! const agent = new Agent({ initialState: { systemPrompt, model, tools }, … });
//! agent.subscribe((event) => { if (event.type === "tool_execution_start") … });
//! await agent.prompt("review this diff");
//! ```
//!
//! `pi-subagents` and `pi-background-tasks` both do this, so an absent
//! `Agent` is a **link-time** failure for them — the whole package stops
//! loading, not just one call. It used to be answered with an empty export
//! table, which is the worst shape: the import resolves and the failure
//! surfaces somewhere else entirely.
//!
//! # The loop runs in Rust; JS drives it
//!
//! [`crate::webassembly`] solved the same shape of problem — a call that has
//! to reach back into JS from inside a synchronous engine call — and the
//! answer there was to move the *driving* into JS. That does not work here,
//! for a different reason worth stating: an agent turn is unbounded in time
//! and takes many tool calls, so there is no "one callback" to service — a
//! `while` loop in the shim would be the agent loop, and then the loop would
//! be in the language that cannot own the state.
//!
//! So the split is the other way round. The loop is
//! [`pi_agent_core::Agent`] on a tokio task, and JavaScript is a
//! *participant* it pulls from:
//!
//! | import | shape | what it does |
//! |---|---|---|
//! | `host_sdk_agent_create(optionsJson)` | sync | build an agent, answer a handle |
//! | `host_sdk_agent_start(handle, inputJson)` | async | queue a prompt, answer a run id at once |
//! | `host_sdk_agent_next(run)` | async | park until the loop has a step for JS |
//! | `host_sdk_agent_reply(run, id, resultJson)` | sync | hand one tool result back |
//! | `host_sdk_agent_abort(handle)` | sync | trip the run's cancel token |
//! | `host_sdk_agent_state(handle)` | sync | the state snapshot `agent.state` reads |
//!
//! The shim's `prompt()` is then a `for` loop over `next`, and every tool
//! call the model makes is one iteration: the loop asks for it, the shim
//! runs the extension's `execute`, the shim answers. Nothing in Rust ever
//! re-enters JavaScript, which is what makes this safe — see
//! `crate::host` for why re-entry is not available at all.
//!
//! # Why the event stream rides the same channel
//!
//! `agent.subscribe` has to see events at the moment they happen, and the
//! loop is the only thing that knows when that is. Rather than a second
//! transport, the run's outbox interleaves [`Step::Event`] with
//! [`Step::Tool`], so ordering between "a tool started" and "a message
//! updated" is the loop's ordering and not two channels' ordering.
//!
//! # The one thing that is not upstream-shaped
//!
//! [`Step::Event`] carries a **translated** event, not a serialized
//! [`pi_agent_core::AgentEvent`]. The two disagree in the field names *and*
//! in what they carry: upstream's `message_start` has a whole
//! `message: AgentMessage`, while the Rust event only has the model id.
//! `to_upstream_event` is the one place that difference is written down, and
//! its tests pin every arm — a consumer that reads
//! `event.toolCallId` should not find `undefined` because the bridge
//! forgot a rename.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use pi_agent_core::{Agent, AgentEvent, AgentOptions, SharedStreamFn, ToolExecutor, ToolOrigin};
use pi_protocol::{ToolCall, ToolDefinition, ToolExecutionMode, ToolResult};

/// Longest `host_sdk_agent_next` parks before reporting "nothing yet".
///
/// A wait, not a deadline: the run's outcome is whatever the loop decides,
/// and a step that has not happened cannot be manufactured. It exists so a
/// driver that stopped polling cannot park the JS thread forever.
const NEXT_SLICE: std::time::Duration = std::time::Duration::from_millis(100);

/// Where the loop's streaming comes from.
///
/// `pi-extensions` deliberately does not depend on the crate that owns the
/// providers, and `AgentOptions::stream_fn` is a `pi-ai` type — so the
/// embedder injects one, the same way [`crate::pi_ai::PiAiStreamRunner`] and
/// [`crate::host::UiRegionHost`] are injected. Without a factory
/// `host_sdk_agent_create` still answers a handle, and the first `start`
/// fails with a named error rather than a panic: an extension that only
/// *constructs* an agent (to read `state`, say) keeps working.
pub trait AgentStreamFactory: Send + Sync + 'static {
    /// The stream function the loop drives every provider call with.
    fn stream_fn(&self) -> SharedStreamFn;
}

// ---------------------------------------------------------------------------
// The run channel
// ---------------------------------------------------------------------------

/// One step the loop hands JavaScript.
#[derive(Debug, Clone, PartialEq)]
enum Step {
    /// A tool call to run. `id` is what `reply` quotes.
    Tool { id: u64, call: ToolCall },
    /// A lifecycle event, already in upstream's `AgentEvent` shape.
    Event(Value),
    /// The run is over, successfully.
    Done,
    /// The run is over, with a failure.
    Failed(String),
}

#[derive(Debug, Default)]
struct RunInner {
    /// Loop → JS, in order.
    outbox: VecDeque<Step>,
    /// JS → loop, keyed by the tool-call id `next` reported.
    replies: HashMap<u64, ToolResult>,
    /// Set once a terminal step is queued, so a `next` that drains the
    /// outbox answers "finished" instead of parking on an empty one.
    finished: bool,
}

/// The two-way channel for one in-flight run.
///
/// `Notify` rather than a `Condvar` because both waits cross an `await`:
/// `next` waits while the loop runs, and `wait_tool` waits inside the loop's
/// own tool dispatch. A `std::sync::Condvar` cannot be awaited, so a design
/// using one would have to block a tokio worker — which panics outright on
/// the `current_thread` runtime every test in this crate uses.
#[derive(Debug, Default)]
struct RunChannel {
    inner: tokio::sync::Mutex<RunInner>,
    signal: Notify,
}

impl RunChannel {
    fn push(&self, step: Step) {
        let terminal = matches!(step, Step::Done | Step::Failed(_));
        {
            let mut inner = self.inner.blocking_lock();
            if terminal {
                inner.finished = true;
            }
            inner.outbox.push_back(step);
        }
        // `notify_waiters` would drop a notification that arrives before
        // the waiter parks; `notify_one` stores a permit, which is what
        // makes the "push happened first" order safe.
        self.signal.notify_one();
    }

    fn answer(&self, id: u64, result: ToolResult) -> Result<(), String> {
        {
            let mut inner = self.inner.blocking_lock();
            if inner.replies.insert(id, result).is_some() {
                return Err(format!("tool call {id} was already answered"));
            }
        }
        self.signal.notify_one();
        Ok(())
    }

    /// Park for the next step, or report that there is nothing yet.
    async fn next(&self) -> Step {
        loop {
            let notified = self.signal.notified();
            tokio::pin!(notified);
            // Register before re-checking the outbox, so a push that lands
            // between the check and the park still wakes this waiter.
            notified.as_mut().enable();
            if let Some(step) = self.take() {
                return step;
            }
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep(NEXT_SLICE) => {
                    if let Some(step) = self.take() { return step; }
                    continue;
                }
            }
        }
    }

    fn take(&self) -> Option<Step> {
        let mut inner = self.inner.blocking_lock();
        if let Some(step) = inner.outbox.pop_front() {
            return Some(step);
        }
        // The outbox drained but the run is finished: the terminal step was
        // already handed out. A second `next` in that state is the driver's
        // bug, not a hang to paper over — but reporting `Done` is the
        // answer that lets a `do/while` driver terminate either way.
        inner.finished.then_some(Step::Done)
    }

    /// Park until the driver answers tool call `id`, or the run is cancelled.
    async fn wait_tool(&self, id: u64, cancel: &CancellationToken) -> Option<ToolResult> {
        loop {
            let notified = self.signal.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(result) = self.inner.blocking_lock().replies.remove(&id) {
                return Some(result);
            }
            if cancel.is_cancelled() {
                return None;
            }
            tokio::select! {
                _ = notified => {}
                _ = cancel.cancelled() => return None,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The tool executor
// ---------------------------------------------------------------------------

/// Routes the loop's tool calls to JavaScript.
///
/// One of these is built per agent, not per run, and holds the *current*
/// run's channel behind a slot. `AgentOptions::tool_executor` is fixed at
/// construction, while runs come and go; a per-run executor would mean
/// rebuilding the agent for every prompt, and an agent owns the transcript
/// that has to survive between them.
struct ExtensionToolExecutor {
    /// The definitions the shim handed over at construction, and the only
    /// thing the model is shown.
    definitions: Vec<ToolDefinition>,
    /// Per-tool execution mode, from the upstream `executionMode` field.
    modes: HashMap<String, ToolExecutionMode>,
    /// The run currently pulling, if any.
    current: Mutex<Option<Arc<RunChannel>>>,
    /// Monotonic tool-call ids.
    next_id: AtomicU64,
}

impl ExtensionToolExecutor {
    fn new(definitions: Vec<ToolDefinition>, modes: HashMap<String, ToolExecutionMode>) -> Self {
        Self {
            definitions,
            modes,
            current: Mutex::new(None),
            next_id: AtomicU64::new(1),
        }
    }

    fn attach(&self, channel: Arc<RunChannel>) {
        *self.current.lock() = Some(channel);
    }

    fn detach(&self) {
        *self.current.lock() = None;
    }
}

#[async_trait]
impl ToolExecutor for ExtensionToolExecutor {
    fn definitions(&self) -> Vec<ToolDefinition> {
        self.definitions.clone()
    }

    fn origin_of(&self, name: &str) -> Option<ToolOrigin> {
        // Every tool this executor knows came from an extension, and saying
        // so is what lets a host that *also* has built-ins resolve the
        // layering without re-deriving it.
        self.definitions
            .iter()
            .any(|definition| definition.name == name)
            .then_some(ToolOrigin::Extension)
    }

    fn execution_mode(&self, tool_name: &str) -> ToolExecutionMode {
        // Upstream's default is `undefined`, which means "use the agent's
        // setting" — so a tool that declared nothing must NOT force
        // serialisation here, or every extension agent would run its tools
        // one at a time and the agent-level `toolExecution` would be
        // unreachable.
        self.modes
            .get(tool_name)
            .copied()
            .unwrap_or(ToolExecutionMode::Parallel)
    }

    async fn execute(
        &self,
        call: &ToolCall,
        signal: CancellationToken,
    ) -> Result<ToolResult, pi_agent_core::AgentError> {
        let Some(channel) = self.current.lock().clone() else {
            return Err(pi_agent_core::AgentError::Tool {
                tool: call.name.clone(),
                message: "no run is driving this agent; a tool call cannot be dispatched"
                    .to_string(),
            });
        };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        channel.push(Step::Tool {
            id,
            call: call.clone(),
        });
        match channel.wait_tool(id, &signal).await {
            Some(result) => Ok(result),
            None => Err(pi_agent_core::AgentError::Tool {
                tool: call.name.clone(),
                message: "the run was aborted before the tool answered".to_string(),
            }),
        }
    }
}

// ---------------------------------------------------------------------------
// The bridge
// ---------------------------------------------------------------------------

struct AgentCell {
    /// The loop. Behind an async mutex because a run holds it for the whole
    /// turn — a run is many tool calls long, and a second concurrent
    /// `prompt` is an error upstream raises rather than a queue.
    agent: tokio::sync::Mutex<Agent>,
    /// Held only to read `running` and take the event receiver, so the two
    /// "is a run in flight" facts cannot disagree.
    gate: Mutex<RunGate>,
    executor: Arc<ExtensionToolExecutor>,
    cancel: CancellationToken,
}

#[derive(Debug, Default)]
struct RunGate {
    running: bool,
    /// The live run's channel, so `abort` can reach it without waiting for
    /// the loop's own lock.
    channel: Option<Arc<RunChannel>>,
}

/// Live agents, keyed by the handle the shim holds.
#[derive(Clone)]
pub(crate) struct AgentBridge {
    cells: Arc<Mutex<HashMap<u64, Arc<AgentCell>>>>,
    next_handle: Arc<AtomicU64>,
    /// Live runs, keyed by the run id `start` answered.
    runs: Arc<Mutex<HashMap<u64, Arc<RunChannel>>>>,
    next_run: Arc<AtomicU64>,
    /// Injected streaming. `None` means the embedder wired nothing, and
    /// `create` still answers a handle so construction-only use works.
    streams: Arc<dyn AgentStreamFactory>,
}

impl AgentBridge {
    pub(crate) fn new(streams: Option<Arc<dyn AgentStreamFactory>>) -> Self {
        Self {
            cells: Arc::new(Mutex::new(HashMap::new())),
            next_handle: Arc::new(AtomicU64::new(1)),
            runs: Arc::new(Mutex::new(HashMap::new())),
            next_run: Arc::new(AtomicU64::new(1)),
            streams: streams.unwrap_or_else(|| Arc::new(NoStreams)),
        }
    }

    fn cell(&self, handle: u64) -> Result<Arc<AgentCell>, String> {
        self.cells
            .lock()
            .get(&handle)
            .cloned()
            .ok_or_else(|| format!("agent {handle} is not a live handle"))
    }

    /// `host_sdk_agent_create`.
    ///
    /// Synchronous because the shim has to answer the handle to the
    /// `Agent` constructor, and an `async` constructor is not a thing
    /// JavaScript has. Everything the options carry is already JSON by the
    /// time it gets here.
    pub(crate) fn create(&self, options: &Value) -> Result<Value, String> {
        let stream_fn = self.streams.stream_fn();
        let initial = options.get("initialState").cloned().unwrap_or(Value::Null);

        let definitions = read_tool_definitions(&initial)?;
        let modes = read_tool_modes(&initial);
        let executor = Arc::new(ExtensionToolExecutor::new(definitions, modes));

        let model = initial
            .get("model")
            .cloned()
            .ok_or_else(|| "Agent: initialState.model is required".to_string())
            .and_then(|model| {
                serde_json::from_value::<pi_protocol::Model>(model)
                    .map_err(|error| format!("Agent: initialState.model: {error}"))
            })?;
        let system_prompt = initial
            .get("systemPrompt")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let tool_execution = match options.get("toolExecution").and_then(Value::as_str) {
            Some("sequential") => ToolExecutionMode::Sequential,
            // Upstream's default is "parallel"; anything unrecognised is
            // that too, because a typo in an extension's config should not
            // silently serialise its whole agent.
            _ => ToolExecutionMode::Parallel,
        };

        // Spelled out in full rather than built with `..base`: every field
        // is a decision, and a field added to `AgentOptions` later should
        // fail to compile here rather than silently take the default of a
        // throwaway base value. The ones left unset are the ones upstream's
        // `Agent` also leaves unset for a caller that did not pass them.
        let agent = Agent::new(AgentOptions {
            model,
            stream_fn,
            system_prompt,
            should_stop_after_turn: None,
            prepare_next_turn: None,
            tool_executor: Some(Arc::clone(&executor) as Arc<dyn ToolExecutor>),
            tool_execution,
            telemetry: None,
            retry: pi_agent_core::RetryPolicy::default(),
            retry_control: None,
            lifecycle: None,
            before_tool_call: None,
            after_tool_call: None,
        });

        // The loop reads its cancellation handle when it runs, so the
        // token is installed once here rather than per run: `abort` then
        // works for a run that has not started yet, which is the case
        // upstream's `AbortSignal` listener hits when the signal fires
        // between `prompt()` returning its promise and the loop starting.
        let cancel = CancellationToken::new();
        let mut agent = agent;
        agent.set_cancellation_token(cancel.clone());
        // Two pieces of restored state, seeded here rather than through
        // `prompt`, because both have to be in place *before* the first turn
        // the loop builds its context from.
        //
        // `activeTools` narrows the executor's definitions to the names
        // upstream's `AgentSession` would have active, ordered by the
        // caller's array the way `setActiveToolsByName` orders them. Absent
        // means "everything the executor defines", which is right for a bare
        // `new Agent({...})` from `pi-subagents` and wrong for a session that
        // was handed a tool list.
        if let Some(names) = initial.get("activeTools").and_then(Value::as_array) {
            let names: Vec<String> = names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            agent.state_mut().set_active_tools(names);
        }
        // `messages` is a resumed transcript: `createAgentSession` threads the
        // existing session's log through `initialState` so a session opened on
        // a JSONL file starts from where the file left off. A line that does
        // not deserialize is skipped rather than failing the create — the file
        // is the durable record, and one bad entry must not make the whole
        // session unopenable.
        if let Some(messages) = initial.get("messages").and_then(Value::as_array) {
            for message in messages {
                if let Ok(message) = serde_json::from_value::<pi_protocol::Message>(message.clone())
                {
                    agent.state_mut().messages.push(message);
                }
            }
        }
        let system_prompt = agent.state().system_prompt.clone();
        let model = agent.model().clone();

        let handle = self.next_handle.fetch_add(1, Ordering::Relaxed);
        self.cells.lock().insert(
            handle,
            Arc::new(AgentCell {
                agent: tokio::sync::Mutex::new(agent),
                gate: Mutex::new(RunGate::default()),
                executor,
                cancel,
            }),
        );
        // The three fields of `agent.state` that are fixed for the agent's
        // lifetime, answered once. The other four — `messages`,
        // `isStreaming`, `pendingToolCalls`, `errorMessage` — are
        // event-driven, and the shim derives them from the same event stream
        // `subscribe` reads. That split is not a shortcut: `state` is a
        // *synchronous* getter upstream, and answering it from the loop's
        // own lock would mean either blocking the JS thread behind a
        // running turn or publishing a snapshot that can be stale by the
        // time it is read. Deriving it from the events it already receives
        // costs nothing and cannot disagree with what the listener saw.
        Ok(json!({
            "handle": handle,
            "systemPrompt": system_prompt,
            "model": model,
        }))
    }

    /// `host_sdk_agent_start`.
    ///
    /// Answers at once with a run id and drives the loop on a tokio task.
    /// It cannot answer *when the run is over* — a turn is unbounded in
    /// time, and a promise that settles minutes later is exactly what the
    /// shim's `prompt()` is, but only if the loop is reachable in between.
    /// Hence the separate `next`.
    pub(crate) fn start(&self, handle: u64, input: &Value) -> Result<Value, String> {
        let cell = self.cell(handle)?;
        let channel = Arc::new(RunChannel::default());
        {
            let mut gate = cell.gate.lock();
            if gate.running {
                return Err(
                    "Agent is already processing a prompt. Use steer() or followUp() to queue \
                     messages, or wait for completion."
                        .to_string(),
                );
            }
            gate.running = true;
            gate.channel = Some(Arc::clone(&channel));
        }
        let run = self.next_run.fetch_add(1, Ordering::Relaxed);
        self.runs.lock().insert(run, Arc::clone(&channel));

        let content = prompt_content(input);
        let executor = Arc::clone(&cell.executor);
        let cleanup_runs = Arc::clone(&self.runs);
        let cleanup_cell = Arc::clone(&cell);
        let task_channel = Arc::clone(&channel);

        // Detached on purpose: the run outlives the call that started it,
        // and the JS side observes that through `next`, not through this
        // future. A spawn handle would only be a way to leak one.
        tokio::spawn(async move {
            executor.attach(Arc::clone(&task_channel));
            // The event fan-out is a second producer on the same outbox, so
            // a listener sees events in the loop's order rather than in
            // whatever order two channels happened to deliver.
            let mut agent = cleanup_cell.agent.lock().await;
            let mut events = agent.subscribe();
            let pump = tokio::spawn(async move {
                while let Some(event) = events.recv().await {
                    let translated = to_upstream_event(&event);
                    if let Some(value) = translated {
                        task_channel.push(Step::Event(value));
                    }
                }
            });
            let outcome = agent.prompt_content(content).await;
            pump.abort();
            executor.detach();
            {
                let mut gate = cleanup_cell.gate.lock();
                gate.running = false;
                gate.channel = None;
            }
            cleanup_runs.lock().remove(&run);
            match outcome {
                Ok(()) => channel.push(Step::Done),
                Err(error) => channel.push(Step::Failed(error.to_string())),
            }
        });

        Ok(json!({ "run": run }))
    }

    /// `host_sdk_agent_next`.
    pub(crate) async fn next(&self, run: u64) -> Result<Value, String> {
        let channel = self
            .runs
            .lock()
            .get(&run)
            .cloned()
            .ok_or_else(|| format!("run {run} is not a live handle"))?;
        Ok(step_to_json(&channel.next().await))
    }

    /// `host_sdk_agent_reply`.
    pub(crate) fn reply(&self, run: u64, id: u64, result: &Value) -> Result<Value, String> {
        let channel = self
            .runs
            .lock()
            .get(&run)
            .cloned()
            .ok_or_else(|| format!("run {run} is not a live handle"))?;
        channel.answer(id, result_from_json(result)?)?;
        Ok(json!({}))
    }

    /// `host_sdk_agent_queue` — the steering / follow-up surface.
    ///
    /// One op rather than four, because they are four spellings of the same
    /// two facts about one queue and a caller that batches them should not
    /// pay four round trips. The *semantic* difference from upstream is
    /// recorded on [`ExtensionToolExecutor`] and on the shim side: upstream
    /// keeps a steering queue and a follow-up queue and drains steering
    /// first, while the Rust loop has one queue drained in arrival order.
    pub(crate) async fn queue(
        &self,
        handle: u64,
        op: &str,
        payload: &Value,
    ) -> Result<Value, String> {
        let cell = self.cell(handle)?;
        let mut agent = cell.agent.lock().await;
        Ok(match op {
            "steer" | "followUp" => {
                let message: pi_protocol::Message =
                    serde_json::from_value(payload.get("message").cloned().unwrap_or(Value::Null))
                        .map_err(|error| format!("Agent.{op}(): {error}"))?;
                agent.queue_mut().push(message);
                json!({})
            }
            "clearAll" => {
                // `drain` empties the queue under the loop's own mode, and
                // the caller wants it gone rather than "drained per policy",
                // so it drains and drops.
                let _ = agent.queue_mut().drain();
                json!({})
            }
            "hasQueued" => json!({ "value": !agent.queue().is_empty() }),
            // `setActiveTools` — upstream's `AgentSession.setActiveToolsByName`.
            // It lives on the queue op because it is the same kind of call: a
            // mutation of agent state the caller can make at any point,
            // including mid-turn, which is why `active_tools` lives in the
            // state rather than the config (see `AgentState`). Names this
            // agent cannot run are kept as given and skipped when the model
            // view is resolved, matching upstream's registry lookup — a tool
            // registered after the call becomes visible without re-issuing it.
            // `null` restores every tool, which is a distinct request from
            // `[]` ("no tools") and so a distinct arm.
            "setActiveTools" => match payload.get("names") {
                Some(Value::Array(names)) => {
                    let names: Vec<String> = names
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                    agent.state_mut().set_active_tools(names);
                    json!({})
                }
                _ => {
                    agent.state_mut().clear_active_tools();
                    json!({})
                }
            },
            other => return Err(format!("Agent: unknown queue op {other}")),
        })
    }

    /// `host_sdk_agent_reset` — upstream's `reset()`.
    ///
    /// Refuses while a run is in flight, for the same reason upstream does:
    /// clearing the transcript underneath a live turn produces a log that
    /// describes neither the run nor what came before it.
    pub(crate) async fn reset(&self, handle: u64) -> Result<Value, String> {
        let cell = self.cell(handle)?;
        if cell.gate.lock().running {
            return Err(
                "Agent is already processing. Wait for completion before resetting.".to_string(),
            );
        }
        let mut agent = cell.agent.lock().await;
        let state = agent.state_mut();
        state.messages.clear();
        state.model_override = None;
        let _ = agent.queue_mut().drain();
        Ok(json!({}))
    }

    /// `host_sdk_agent_abort`.
    ///
    /// Synchronous, and it has to be: upstream's `abort()` returns `void`
    /// and is called from an `AbortSignal` listener, where there is nothing
    /// to await. The token is the whole mechanism — the loop observes it and
    /// the pending tool dispatch gives up.
    pub(crate) fn abort(&self, handle: u64) -> Result<Value, String> {
        let cell = self.cell(handle)?;
        cell.cancel.cancel();
        Ok(json!({}))
    }
}

/// The stream factory a host with no providers wired gets.
struct NoStreams;

impl AgentStreamFactory for NoStreams {
    fn stream_fn(&self) -> SharedStreamFn {
        // Yields one `Error` event and stops, which is the shape
        // `StreamFn`'s contract asks for: providers are required to encode
        // every failure *in* the stream rather than by panicking, so the
        // loop reports it as a provider error and the shim surfaces it the
        // way any other provider failure is surfaced. What matters most is
        // that constructing an agent still works — `state`, `subscribe` and
        // `abort` do not stream, and an extension that only builds an agent
        // to read its transcript should not need a provider.
        Arc::new(NoStreamFn)
    }
}

struct NoStreamFn;

#[async_trait]
impl pi_agent_core::StreamFn for NoStreamFn {
    async fn stream_simple(
        &self,
        _model: &pi_protocol::Model,
        _ctx: &pi_protocol::Context,
        _options: &pi_agent_core::SimpleStreamOptions,
    ) -> Result<pi_agent_core::AssistantMessageEventStream, pi_agent_core::StreamError> {
        let message = pi_protocol::AssistantMessageEvent::Error {
            message: "no provider stream is wired into this host".to_string(),
        };
        Ok(Box::pin(futures::stream::once(async move { Ok(message) })))
    }
}

// ---------------------------------------------------------------------------
// Translation
// ---------------------------------------------------------------------------

/// The tool definitions the shim handed over, in the order it declared them.
///
/// The order is the model's tie-breaker when two tools are equally plausible
/// and the prompt budgets are tight, so it is preserved rather than sorted.
fn read_tool_definitions(initial: &Value) -> Result<Vec<ToolDefinition>, String> {
    let tools = initial
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    tools
        .iter()
        .map(|tool| {
            serde_json::from_value::<ToolDefinition>(tool.clone())
                .map_err(|error| format!("Agent: initialState.tools: {error}"))
        })
        .collect()
}

/// Per-tool execution modes, keyed by name.
///
/// Separate from the definitions because upstream's `ToolDefinition` has
/// no such field: `executionMode` is a `pi-agent-core` `AgentTool` field
/// (`packages/agent/src/types.ts`), and the shim sends it beside the
/// definition. Reading it off the definition would silently drop every
/// tool that asked for `sequential` and run it in parallel instead.
fn read_tool_modes(initial: &Value) -> HashMap<String, ToolExecutionMode> {
    let Some(tools) = initial.get("tools").and_then(Value::as_array) else {
        return HashMap::new();
    };
    tools
        .iter()
        .filter_map(|tool| {
            let name = tool.get("name")?.as_str()?;
            let mode = match tool.get("executionMode").and_then(Value::as_str) {
                Some("sequential") => ToolExecutionMode::Sequential,
                _ => return None,
            };
            Some((name.to_string(), mode))
        })
        .collect()
}

/// `agent.prompt(input)`'s argument, as content blocks.
///
/// Upstream accepts a string, a single `AgentMessage`, or an array of them,
/// and an optional second `images` argument. Only the string and the array
/// of messages are produced by the shim, and both reduce to the same thing
/// here: a list of content blocks for one user message.
fn prompt_content(input: &Value) -> Vec<pi_protocol::Content> {
    match input {
        Value::String(text) => vec![pi_protocol::Content::text(text)],
        Value::Array(messages) => {
            // A batch of *messages*, not of content blocks. Concatenating
            // their content is what the loop wants — it enqueues one user
            // message — and it is what upstream does with
            // `normalizePromptInput`, which flattens a batch into a single
            // `runPromptMessages` call.
            let mut content = Vec::new();
            for message in messages {
                match message.get("content") {
                    Some(Value::Array(blocks)) => {
                        for block in blocks {
                            if let Ok(block) =
                                serde_json::from_value::<pi_protocol::Content>(block.clone())
                            {
                                content.push(block);
                            }
                        }
                    }
                    Some(Value::String(text)) => content.push(pi_protocol::Content::text(text)),
                    _ => {}
                }
            }
            if content.is_empty() {
                content.push(pi_protocol::Content::text(""));
            }
            content
        }
        _ => vec![pi_protocol::Content::text("")],
    }
}

fn step_to_json(step: &Step) -> Value {
    match step {
        Step::Tool { id, call } => json!({
            "kind": "tool",
            "id": id,
            "name": call.name,
            "toolCallId": call.id,
            "args": call.arguments,
        }),
        Step::Event(event) => json!({ "kind": "event", "event": event }),
        Step::Done => json!({ "kind": "done" }),
        Step::Failed(message) => json!({ "kind": "failed", "message": message }),
    }
}

/// The shim's answer to a tool call, as a [`ToolResult`].
///
/// The envelope is [`ToolExecutionOutcome`] — the one `_pi_execute_tool`
/// already returns — because that is what an extension's `execute`
/// produces. Reusing it means a tool written once works here *and* in the
/// host's own tool path, with no second shape for an author to learn and no
/// second spelling to keep in sync.
///
/// A tool that threw never reaches this: `_pi_execute_tool` catches and
/// reports `isError: true` with the message as its content, so the model
/// sees a failed tool rather than a dead run. That is the same outcome
/// upstream produces, and it is why there is no `ok: false` arm here.
fn result_from_json(answer: &Value) -> Result<ToolResult, String> {
    let outcome: crate::host::ToolExecutionOutcome = serde_json::from_value(answer.clone())
        .map_err(|error| format!("Agent: malformed tool answer: {error}"))?;
    let content = match outcome.content.into_iter().next() {
        Some(block) => serde_json::from_value::<pi_protocol::Content>(block)
            .unwrap_or_else(|_| pi_protocol::Content::text("")),
        None => pi_protocol::Content::text(""),
    };
    Ok(ToolResult {
        tool_call_id: answer
            .get("toolCallId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        content: Box::new(content),
        is_error: outcome.is_error,
        details: outcome.details,
        added_tool_names: None,
        images: Vec::new(),
    })
}

/// Add upstream's `parentToolCallId` to a `tool_execution_*` event of a call another tool made
/// through `ctx.executeTool()`.
fn with_parent(mut event: Value, parent_tool_call_id: &Option<String>) -> Value {
    if let (Some(parent), Some(object)) = (parent_tool_call_id, event.as_object_mut()) {
        object.insert(
            "parentToolCallId".to_string(),
            Value::String(parent.clone()),
        );
    }
    event
}

/// Translate one Rust [`AgentEvent`] into upstream's `AgentEvent` shape.
///
/// `None` for the events upstream does not publish to `subscribe`, which is
/// [`AgentEvent::Error`] and [`AgentEvent::UserMessage`]: both are the loop
/// telling *its* caller something, and upstream's `Agent` does not surface
/// either to a subscriber. Inventing a `type` for them would be worse than
/// dropping them — a listener that switches on `type` would take a branch no
/// upstream listener can take.
///
/// The renames are the load-bearing part. Upstream's field names are
/// camelCase (`toolCallId`, `toolName`), and `pi-subagents`' watchdog reads
/// exactly `event.type === "tool_execution_start"`.
pub(crate) fn to_upstream_event(event: &AgentEvent) -> Option<Value> {
    let value = match event {
        AgentEvent::AgentStart => json!({ "type": "agent_start" }),
        AgentEvent::AgentEnd { messages } => json!({
            "type": "agent_end",
            "messages": messages,
        }),
        AgentEvent::TurnStart => json!({ "type": "turn_start" }),
        AgentEvent::TurnEnd {
            message,
            tool_results,
        } => json!({
            "type": "turn_end",
            "message": message,
            "toolResults": tool_results,
        }),
        AgentEvent::MessageStart { message } => json!({
            "type": "message_start",
            // Upstream carries the whole message, and so does this event
            // now: the assistant snapshot is the model with empty content
            // (`agent-loop.ts:321`), and a user / tool-result message
            // arrives with its real body. A consumer that reads
            // `message.content` therefore gets an array either way.
            "message": message,
        }),
        AgentEvent::MessageUpdate(update) => json!({
            "type": "message_update",
            // Upstream pairs the partial message with the provider event
            // that produced it. The Rust event *is* the provider event, so
            // it goes in the second slot and the first is filled with the
            // same empty shell `message_start` uses — a consumer that
            // accumulates `event.message.content` across updates gets `[]`
            // rather than a missing property, and one that switches on
            // `assistantMessageEvent.type` gets the real discriminant.
            "message": {
                "role": "assistant",
                "content": [],
                "model": Value::Null,
            },
            "assistantMessageEvent": update,
        }),
        AgentEvent::MessageEnd { message } => json!({
            "type": "message_end",
            "message": message,
        }),
        AgentEvent::ToolExecutionStart {
            call,
            parent_tool_call_id,
        } => with_parent(
            json!({
                "type": "tool_execution_start",
                "toolCallId": call.id,
                "toolName": call.name,
                "args": call.arguments,
            }),
            parent_tool_call_id,
        ),
        AgentEvent::ToolExecutionUpdate {
            tool_call_id,
            tool_name,
            delta,
            parent_tool_call_id,
        } => with_parent(
            json!({
                "type": "tool_execution_update",
                "toolCallId": tool_call_id,
                "toolName": tool_name,
                "partialResult": delta,
            }),
            parent_tool_call_id,
        ),
        AgentEvent::ToolExecutionEnd {
            result,
            tool_name,
            duration_ms,
            parent_tool_call_id,
        } => with_parent(
            json!({
                "type": "tool_execution_end",
                "toolCallId": result.tool_call_id,
                "toolName": tool_name,
                "result": result.content,
                "isError": result.is_error,
                "durationMs": duration_ms,
            }),
            parent_tool_call_id,
        ),
        // Upstream publishes `agent_settled` to extensions
        // (`core/extensions/types.ts:1285`), so this is a real event to a
        // listener, not an internal edge.
        AgentEvent::AgentSettled => json!({ "type": "agent_settled" }),
        // Not published to `subscribe` upstream: the loop telling *its*
        // caller something, which a subscriber never sees. Inventing a
        // `type` for them would be worse than dropping them — a listener
        // that switches on `type` would take a branch no upstream listener
        // can take. A new variant added to `AgentEvent` fails to compile
        // here, which is the intended way to find out.
        //
        // `ToolResultMessage` is the exception worth naming: upstream does
        // publish the equivalent `message_start` / `message_end` pair, but
        // this function maps one event to one JSON object and the pair is
        // two. An extension already has the result through
        // `tool_execution_end`, so emitting a half of the pair would be
        // worse than emitting neither.
        // Upstream *does* publish a rename to extensions
        // (`core/extensions/types.ts:1260`), so this is a real event.
        AgentEvent::SessionInfoChanged { name } => json!({
            "type": "session_info_changed",
            "name": name,
        }),
        // The rest of the session layer is interactive-only upstream:
        // `queue_update`, `compaction_start` / `compaction_end`,
        // `entry_appended` and `thinking_level_changed` are members of
        // `AgentSessionEvent` but have no `on(...)` entry in the extension
        // API, so a subscriber never sees them. Dropping them is what
        // upstream does, not a gap in this mapping.
        //
        // (Extensions get compaction through `session_compact` /
        // `session_compact_failed` and thinking-level changes through
        // `thinking_level_select` — different events with different
        // payloads, both already routed by this crate's own handlers.)
        AgentEvent::UserMessage(_)
        | AgentEvent::ToolResultMessage(_)
        | AgentEvent::Error(_)
        | AgentEvent::QueueUpdate { .. }
        | AgentEvent::CompactionStart { .. }
        | AgentEvent::CompactionEnd { .. }
        | AgentEvent::EntryAppended { .. }
        | AgentEvent::AutoRetryStart { .. }
        | AgentEvent::AutoRetryEnd { .. }
        | AgentEvent::SummarizationRetryScheduled { .. }
        | AgentEvent::SummarizationRetryAttemptStart { .. }
        | AgentEvent::SummarizationRetryFinished
        | AgentEvent::BashExecutionUpdate { .. }
        | AgentEvent::ThinkingLevelChanged { .. } => {
            return None;
        }
    };
    Some(value)
}
