//! Host side of an execution, shared by every place a VM can run.
//!
//! The host owns everything the script must not influence: the tool table, call records, output,
//! the deadline, the caller's abort signal, and the decoding of what the VM reports. The VM itself
//! runs somewhere a [`VmLauncher`] decides: a dedicated thread ([`crate::runtime::host`]), the
//! calling task's thread ([`crate::runtime::inline`]), or another isolate reached over an
//! exchange ([`crate::runtime::remote`]). The two sides only exchange the messages in
//! [`crate::runtime::protocol`], so the launchers differ in transport and termination, not in
//! behavior.
//!
//! Lifecycle of one execution:
//! 1. `Execution::start` arms the deadline and abort watcher, spawns the event pump, and asks the
//!    launcher for a channel.
//! 2. Messages from the VM arrive through [`VmEvents::message`] and are handled strictly in
//!    order by the pump; tool calls run as tasks and their results go back through
//!    [`VmChannel::post`]. Replies produced before the launcher has returned its channel are
//!    queued and flushed when it arrives. Events are queued, never handled inside the VM's
//!    callback, so host code never re-enters a VM that is still running.
//! 3. The first terminal event wins: `done`, `crash`, a launcher failure, the deadline, or an
//!    abort. `finish` cancels pending tool calls, asks the channel to stop, and resolves the
//!    result once that request completes. A thread or remote VM may exit later. Later events are
//!    ignored.
//!
//! The launcher, not this module, is responsible for actually stopping a running VM: a thread's
//! VM is interrupted, an in-task VM is interrupted and disposed, and a remote VM is told to stop
//! at its next exchange.

use super::protocol::{Deterministic, HostToVm, VmGlobal, VmStartData, VmToHost, VmTool};
use crate::identifier::{is_identifier, to_codemode_identifier};
use crate::types::{
    AbortSignal, CallTarget, CodemodeCall, CodemodeCallStatus, CodemodeCompleted,
    CodemodeDeclaredGlobal, CodemodeDeclaredTool, CodemodeDuring, CodemodeError, CodemodeErrorKind,
    CodemodeHostCall, CodemodeOutcome, CodemodeOutputItem, CodemodeResult, CodemodeRunOptions,
    CodemodeStoreWrites, CodemodeTool, Deadline, ExecuteOptions, SandboxOptions, ToolContext,
};
use futures::future::BoxFuture;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const RESERVED_GLOBALS: [&str; 9] = [
    "tools",
    "ALL_TOOLS",
    "console",
    "text",
    "image",
    "exit",
    "globalThis",
    "store",
    "load",
];

/// How long a tool may keep running after its call was cancelled before its future is dropped.
/// Cancellation is cooperative (the tool sees [`ToolContext::signal`]); the grace period lets a
/// well-behaved tool clean up, and bounds the memory of one that ignores the signal.
pub const TOOL_CANCEL_GRACE: Duration = Duration::from_secs(1);

/// An error of the sandbox API itself (invalid names, a closed sandbox, a bad `deliver`), as
/// opposed to a failed script, which is a [`CodemodeResult`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxError(pub String);

impl fmt::Display for SandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SandboxError {}

fn err<T>(message: impl Into<String>) -> Result<T, SandboxError> {
    Err(SandboxError(message.into()))
}

/// The host's handle on a running VM.
pub trait VmChannel: Send + Sync {
    fn post(&self, message: HostToVm);
    /// Requests VM shutdown. Called once; may resolve before a thread or remote VM exits.
    fn stop(&self) -> BoxFuture<'static, ()>;
}

/// Starts a VM for one execution. Errors become `sandbox` errors with the message. The VM may
/// start reporting messages before the returned future resolves.
pub trait VmLauncher: Send + Sync {
    fn launch(
        &self,
        data: VmStartData,
        events: VmEvents,
    ) -> BoxFuture<'static, Result<Box<dyn VmChannel>, String>>;
}

enum Event {
    Message(VmToHost),
    Failure(CodemodeError),
    Abort(String),
    CallDone {
        id: u64,
        result: crate::types::ToolResult,
    },
}

/// Callbacks a launcher uses to report what its VM does. Cheap to clone; never blocks.
#[derive(Clone)]
pub struct VmEvents {
    on_message: Arc<dyn Fn(VmToHost) + Send + Sync>,
    on_failure: Arc<dyn Fn(CodemodeError) + Send + Sync>,
}

impl VmEvents {
    /// Events delivered to custom handlers, for launchers' own consumers such as the remote
    /// server. Handlers run on whatever thread the VM reports from and must not block.
    pub fn new(
        on_message: impl Fn(VmToHost) + Send + Sync + 'static,
        on_failure: impl Fn(CodemodeError) + Send + Sync + 'static,
    ) -> Self {
        Self {
            on_message: Arc::new(on_message),
            on_failure: Arc::new(on_failure),
        }
    }

    fn to_execution(tx: mpsc::UnboundedSender<Event>) -> Self {
        let failures = tx.clone();
        Self::new(
            move |message| {
                let _ = tx.send(Event::Message(message));
            },
            move |error| {
                let _ = failures.send(Event::Failure(error));
            },
        )
    }

    /// A message from the VM. Validated by the host, so launchers can pass through anything they
    /// decode.
    pub fn message(&self, message: VmToHost) {
        (self.on_message)(message);
    }

    /// The VM failed or stopped outside the bridge, for example a thread panic or a remote error.
    pub fn failure(&self, error: CodemodeError) {
        (self.on_failure)(error);
    }
}

fn error_message(error: impl fmt::Display) -> String {
    error.to_string()
}

/// The prelude that serializes values for the host runs in the same VM as the script, so a script
/// that patches built-ins (for example `Array.prototype.toJSON`) can make it send malformed data.
/// Payloads that do not decode fail the execution as a sandbox error.
#[derive(Debug)]
struct BridgeError(String);

fn parse_bridge_json(json: &str, what: &str) -> Result<Value, BridgeError> {
    serde_json::from_str(json).map_err(|_| BridgeError(format!("{what} is not valid JSON")))
}

fn parse_store_writes(json: &str) -> Result<CodemodeStoreWrites, BridgeError> {
    let Value::Array(entries) = parse_bridge_json(json, "store writes")? else {
        return Err(BridgeError("store writes are not an array".into()));
    };
    let malformed = || BridgeError("store writes contain a malformed entry".into());
    let mut writes = CodemodeStoreWrites::default();
    for entry in entries {
        let Value::Array(entry) = entry else {
            return Err(malformed());
        };
        let Some(Value::String(key)) = entry.first() else {
            return Err(malformed());
        };
        match entry.len() {
            1 => writes.delete.push(key.clone()),
            2 => {
                let Value::String(value) = &entry[1] else {
                    return Err(malformed());
                };
                let parsed = parse_bridge_json(
                    value,
                    &format!(
                        "store value for {}",
                        serde_json::to_string(key).unwrap_or_default()
                    ),
                )?;
                writes.set.insert(key.clone(), parsed);
            }
            _ => return Err(malformed()),
        }
    }
    Ok(writes)
}

fn parse_script_error(json: &str) -> Result<CodemodeError, BridgeError> {
    let Value::Object(parsed) = parse_bridge_json(json, "script error")? else {
        return Err(BridgeError("script error is not an object".into()));
    };
    let text = |key: &str| -> Result<Option<String>, BridgeError> {
        match parsed.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(BridgeError("script error is malformed".into())),
        }
    };
    let Some(message) = text("message")? else {
        return Err(BridgeError("script error is malformed".into()));
    };
    Ok(CodemodeError {
        kind: CodemodeErrorKind::Script,
        name: text("name")?,
        message,
        stack: text("stack")?,
    })
}

/// Checks global names: identifiers or `namespace.member`, not shadowing a built-in global or
/// each other.
fn check_globals<'a>(names: impl Iterator<Item = &'a str>) -> Result<(), SandboxError> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut namespaces: HashSet<&str> = HashSet::new();
    let mut all: Vec<&str> = Vec::new();
    for name in names {
        let parts: Vec<&str> = name.split('.').collect();
        if parts.len() > 2
            || !parts.iter().all(|part| is_identifier(part))
            || RESERVED_GLOBALS.contains(&parts[0])
        {
            return err(format!("Invalid global name \"{name}\""));
        }
        if !seen.insert(name) {
            return err(format!("Global \"{name}\" is already registered"));
        }
        if parts.len() == 2 {
            namespaces.insert(parts[0]);
        }
        all.push(name);
    }
    for namespace in namespaces {
        if seen.contains(namespace) {
            return err(format!(
                "Global \"{namespace}\" conflicts with the namespace \"{namespace}\""
            ));
        }
    }
    Ok(())
}

fn serialize_store(store: &Map<String, Value>) -> BTreeMap<String, String> {
    store
        .iter()
        .filter_map(|(key, value)| {
            serde_json::to_string(value)
                .ok()
                .map(|json| (key.clone(), json))
        })
        .collect()
}

/// Callbacks of a host-controlled run: its calls go to the caller, which answers them with `deliver()`.
#[derive(Clone)]
pub(crate) struct Control {
    pub on_started: Option<crate::types::OnStarted>,
    pub on_call: crate::types::OnCall,
    pub on_idle: Option<crate::types::OnIdle>,
}

#[derive(Clone, Default)]
pub(crate) struct Executors {
    pub tools: HashMap<String, CodemodeTool>,
    pub globals: HashMap<String, CodemodeTool>,
}

pub(crate) struct ExecutionOptions {
    pub code: String,
    pub tools: Vec<CodemodeDeclaredTool>,
    pub globals: Vec<CodemodeDeclaredGlobal>,
    /// Run the script's calls; unused when `control` is set.
    pub executors: Executors,
    pub timeout: Option<Duration>,
    pub signal: Option<AbortSignal>,
    pub memory_limit_bytes: Option<usize>,
    pub store: BTreeMap<String, String>,
    pub deterministic: Option<Deterministic>,
    pub control: Option<Control>,
    pub launcher: Arc<dyn VmLauncher>,
}

struct PendingCall {
    /// Index into `State::calls`; globals are not recorded.
    record: Option<usize>,
    started_at: Instant,
    token: CancellationToken,
}

#[derive(Default)]
struct State {
    finished: bool,
    channel: Option<Arc<dyn VmChannel>>,
    /// Replies produced before the launcher returned the channel.
    unsent: Vec<HostToVm>,
    /// Result numbers `deliver()` used.
    delivered: HashSet<u64>,
    output: Vec<CodemodeOutputItem>,
    calls: Vec<CodemodeCall>,
    pending: HashMap<u64, PendingCall>,
    timer: Option<JoinHandle<()>>,
    watcher: Option<JoinHandle<()>>,
}

/// One script run in its own VM.
pub(crate) struct Execution {
    state: Mutex<State>,
    events: mpsc::UnboundedSender<Event>,
    result: Arc<watch::Sender<Option<CodemodeResult>>>,
    executors: Executors,
    control: Option<Control>,
    /// Whether the execution has its outcome; readable without the state lock.
    finished: AtomicBool,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn payload_of(value: &Option<Value>) -> Option<String> {
    value
        .as_ref()
        .map(|value| serde_json::to_string(value).unwrap_or_else(|_| "null".into()))
}

impl Execution {
    /// Must run inside a tokio runtime: the pump, deadline, and tool calls are tasks.
    pub(crate) fn start(options: ExecutionOptions) -> Arc<Execution> {
        let (tx, rx) = mpsc::unbounded_channel();
        let (result, _) = watch::channel(None);
        let execution = Arc::new(Execution {
            state: Mutex::new(State::default()),
            events: tx.clone(),
            result: Arc::new(result),
            executors: options.executors,
            control: options.control,
            finished: AtomicBool::new(false),
        });

        if let Some(timeout) = options.timeout {
            let events = tx.clone();
            let handle = tokio::spawn(async move {
                tokio::time::sleep(timeout).await;
                let _ = events.send(Event::Failure(CodemodeError::new(
                    CodemodeErrorKind::Timeout,
                    format!("Execution timed out after {} ms", timeout.as_millis()),
                )));
            });
            lock(&execution.state).timer = Some(handle);
        }

        if let Some(signal) = options.signal {
            let abort_message = |signal: &AbortSignal| {
                signal
                    .reason()
                    .unwrap_or_else(|| "Execution aborted".to_string())
            };
            if signal.is_aborted() {
                execution.finish(
                    Some(CodemodeError::new(
                        CodemodeErrorKind::Aborted,
                        abort_message(&signal),
                    )),
                    None,
                    None,
                    None,
                );
                return execution;
            }
            let events = tx.clone();
            let handle = tokio::spawn(async move {
                signal.cancelled().await;
                let _ = events.send(Event::Abort(abort_message(&signal)));
            });
            lock(&execution.state).watcher = Some(handle);
        }

        let data = VmStartData {
            code: options.code,
            tools: options
                .tools
                .iter()
                .map(|tool| VmTool {
                    name: tool.name.clone(),
                    js_name: tool
                        .js_name
                        .clone()
                        .unwrap_or_else(|| to_codemode_identifier(&tool.name)),
                    description: tool.description.clone().unwrap_or_default(),
                })
                .collect(),
            globals: options
                .globals
                .iter()
                .map(|global| VmGlobal {
                    name: global.name.clone(),
                    spread: global.spread,
                })
                .collect(),
            memory_limit_bytes: options.memory_limit_bytes,
            store: options.store,
            deterministic: options.deterministic,
        };

        let pump = execution.clone();
        tokio::spawn(async move {
            let mut rx = rx;
            while let Some(event) = rx.recv().await {
                pump.handle(event);
                if pump.is_finished() {
                    break;
                }
            }
        });

        let launching = execution.clone();
        let events = VmEvents::to_execution(tx);
        let launch = options.launcher.launch(data, events);
        tokio::spawn(async move {
            match launch.await {
                Ok(channel) => launching.on_launched(Arc::from(channel)),
                Err(message) => {
                    let _ = launching.events.send(Event::Failure(CodemodeError::new(
                        CodemodeErrorKind::Sandbox,
                        message,
                    )));
                }
            }
        });
        execution
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    /// The result, once the execution has finished and its VM was asked to stop.
    pub(crate) async fn wait(&self) -> CodemodeResult {
        let mut receiver = self.result.subscribe();
        let waited = receiver.wait_for(|result| result.is_some()).await;
        // The sender lives as long as `self`, so the wait cannot fail.
        let result = waited.expect("result sender dropped").clone();
        result.expect("checked by wait_for")
    }

    pub(crate) fn abort(&self, message: &str) {
        let _ = self.events.send(Event::Abort(message.to_string()));
    }

    fn on_launched(&self, channel: Arc<dyn VmChannel>) {
        let flushed = {
            let mut state = lock(&self.state);
            if state.finished {
                drop(state);
                tokio::spawn(channel.stop());
                return;
            }
            state.channel = Some(channel.clone());
            std::mem::take(&mut state.unsent)
        };
        for message in flushed {
            channel.post(message);
        }
    }

    fn post(&self, message: HostToVm) {
        let channel = {
            let mut state = lock(&self.state);
            match &state.channel {
                Some(channel) => channel.clone(),
                None => {
                    state.unsent.push(message);
                    return;
                }
            }
        };
        channel.post(message);
    }

    /// `CodemodeRun::deliver`.
    pub(crate) fn deliver(
        &self,
        seq: u64,
        now: f64,
        id: u64,
        outcome: CodemodeOutcome,
    ) -> Result<(), SandboxError> {
        let message = {
            let mut state = lock(&self.state);
            if state.finished {
                return Ok(());
            }
            if !now.is_finite() {
                return err(format!(
                    "The clock value of result {seq} is not a finite number"
                ));
            }
            if seq < 1 || state.delivered.contains(&seq) {
                return err(format!(
                    "Result number {seq} is not a positive integer used once"
                ));
            }
            if !state.pending.contains_key(&id) {
                return err(format!("Call {id} is not waiting for a result"));
            }
            if let CodemodeOutcome::Err {
                properties: Some(properties),
                ..
            } = &outcome
            {
                if !properties.is_object() {
                    return err(format!("The properties of result {seq} are not an object"));
                }
            }
            let (ok, payload, properties) = match &outcome {
                CodemodeOutcome::Ok(value) => (true, payload_of(value), None),
                CodemodeOutcome::Err {
                    message,
                    properties,
                } => (
                    false,
                    Some(message.clone()),
                    properties
                        .as_ref()
                        .map(|p| serde_json::to_string(p).unwrap_or_else(|_| "{}".into())),
                ),
            };
            state.delivered.insert(seq);
            let pending = state.pending.remove(&id).expect("checked above");
            if let Some(index) = pending.record {
                let call = &mut state.calls[index];
                call.status = if ok {
                    CodemodeCallStatus::Ok
                } else {
                    CodemodeCallStatus::Error
                };
                call.duration_ms = pending.started_at.elapsed().as_secs_f64() * 1000.0;
            }
            HostToVm {
                id,
                ok,
                payload,
                seq: Some(seq),
                now: Some(now),
                properties,
            }
        };
        self.post(message);
        Ok(())
    }

    fn handle(&self, event: Event) {
        match event {
            Event::Message(message) => self.receive(message),
            Event::Failure(error) => self.finish(Some(error), None, None, None),
            Event::Abort(message) => self.finish(
                Some(CodemodeError::new(CodemodeErrorKind::Aborted, message)),
                None,
                None,
                None,
            ),
            Event::CallDone { id, result } => self.call_done(id, result),
        }
    }

    /// A failure here would otherwise leave the execution unsettled.
    fn receive(&self, message: VmToHost) {
        if let Err(error) = self.handle_message(message) {
            self.finish(
                Some(CodemodeError::new(
                    CodemodeErrorKind::Sandbox,
                    format!(
                        "Sandbox bridge broken: {}. The script may have modified built-ins such as a prototype's toJSON.",
                        error.0
                    ),
                )),
                None,
                None,
                None,
            );
        }
    }

    fn handle_message(&self, message: VmToHost) -> Result<(), BridgeError> {
        if self.is_finished() {
            return Ok(());
        }
        match message {
            VmToHost::Output { item } => lock(&self.state).output.push(item),
            VmToHost::Call {
                id,
                target,
                name,
                args,
            } => {
                if lock(&self.state).pending.contains_key(&id) {
                    return Err(BridgeError(format!("duplicate call id {id}")));
                }
                if let Some(control) = &self.control {
                    self.forward_call(id, target, name, args, control)?;
                } else {
                    self.handle_call(id, target, name, args);
                }
            }
            VmToHost::Started { fingerprint } => {
                if let Some(on_started) = self.control.as_ref().and_then(|c| c.on_started.as_ref())
                {
                    on_started(fingerprint);
                }
            }
            VmToHost::Idle { seq, issued } => {
                if let Some(on_idle) = self.control.as_ref().and_then(|c| c.on_idle.as_ref()) {
                    on_idle(seq, issued);
                }
            }
            VmToHost::Done {
                ok,
                value,
                writes,
                error,
                during,
            } => {
                // Decode everything before finish(), which must not fail once it starts.
                if !ok {
                    let Some(error) = error else {
                        return Err(BridgeError("failed done message has no error".into()));
                    };
                    let error = parse_script_error(&error)?;
                    self.finish(Some(error), None, None, during);
                } else {
                    let value = match value {
                        None => None,
                        Some(json) => Some(parse_bridge_json(&json, "return value")?),
                    };
                    let Some(writes) = writes else {
                        return Err(BridgeError("done message has no store writes".into()));
                    };
                    let writes = parse_store_writes(&writes)?;
                    self.finish(None, value, Some(writes), during);
                }
            }
            VmToHost::Crash { message } => self.finish(
                Some(CodemodeError::new(CodemodeErrorKind::Sandbox, message)),
                None,
                None,
                None,
            ),
        }
        Ok(())
    }

    /// A host-controlled run: record the call and hand it to the caller, which answers with `deliver()`.
    fn forward_call(
        &self,
        id: u64,
        target: CallTarget,
        name: String,
        args: Option<String>,
        control: &Control,
    ) -> Result<(), BridgeError> {
        let args = match args {
            None => None,
            Some(json) => Some(parse_bridge_json(&json, "call arguments")?),
        };
        {
            let mut state = lock(&self.state);
            let record = (target == CallTarget::Tool).then(|| {
                state.calls.push(CodemodeCall {
                    name: name.clone(),
                    status: CodemodeCallStatus::Cancelled,
                    duration_ms: 0.0,
                });
                state.calls.len() - 1
            });
            state.pending.insert(
                id,
                PendingCall {
                    record,
                    started_at: Instant::now(),
                    token: CancellationToken::new(),
                },
            );
        }
        (control.on_call)(CodemodeHostCall {
            id,
            target,
            name,
            args,
        });
        Ok(())
    }

    fn handle_call(&self, id: u64, target: CallTarget, name: String, args: Option<String>) {
        let is_tool = target == CallTarget::Tool;
        let token = CancellationToken::new();
        {
            let mut state = lock(&self.state);
            let record = is_tool.then(|| {
                state.calls.push(CodemodeCall {
                    name: name.clone(),
                    status: CodemodeCallStatus::Cancelled,
                    duration_ms: 0.0,
                });
                state.calls.len() - 1
            });
            state.pending.insert(
                id,
                PendingCall {
                    record,
                    started_at: Instant::now(),
                    token: token.clone(),
                },
            );
        }

        let table = if is_tool {
            &self.executors.tools
        } else {
            &self.executors.globals
        };
        let started: Result<crate::types::ToolFuture, String> = (|| {
            let tool = table.get(&name).ok_or_else(|| {
                format!(
                    "Unknown {} \"{name}\"",
                    if is_tool { "tool" } else { "global" }
                )
            })?;
            let args: Option<Value> = match &args {
                None => None,
                Some(json) => Some(serde_json::from_str(json).map_err(error_message)?),
            };
            // Runs now, in the order the script made its calls; only the future is concurrent.
            Ok((tool.execute)(
                args,
                ToolContext {
                    signal: token.clone(),
                },
            ))
        })();

        let events = self.events.clone();
        match started {
            Err(message) => {
                let _ = events.send(Event::CallDone {
                    id,
                    result: Err(message),
                });
            }
            Ok(future) => {
                tokio::spawn(async move {
                    let result = run_tool(future, token).await;
                    let _ = events.send(Event::CallDone { id, result });
                });
            }
        }
    }

    fn call_done(&self, id: u64, result: crate::types::ToolResult) {
        let reply = {
            let mut state = lock(&self.state);
            // Already cancelled by finish(): the record keeps "cancelled" and the VM is gone or going.
            let Some(pending) = state.pending.remove(&id) else {
                return;
            };
            let (ok, payload) = match result {
                Ok(value) => (true, payload_of(&value)),
                Err(message) => (false, Some(message)),
            };
            if let Some(index) = pending.record {
                let call = &mut state.calls[index];
                call.status = if ok {
                    CodemodeCallStatus::Ok
                } else {
                    CodemodeCallStatus::Error
                };
                call.duration_ms = pending.started_at.elapsed().as_secs_f64() * 1000.0;
            }
            HostToVm {
                id,
                ok,
                payload,
                seq: None,
                now: None,
                properties: None,
            }
        };
        self.post(reply);
    }

    fn finish(
        &self,
        error: Option<CodemodeError>,
        value: Option<Value>,
        writes: Option<CodemodeStoreWrites>,
        during: Option<CodemodeDuring>,
    ) {
        let (result, channel) = {
            let mut state = lock(&self.state);
            if state.finished {
                return;
            }
            state.finished = true;
            self.finished.store(true, Ordering::SeqCst);
            if let Some(timer) = state.timer.take() {
                timer.abort();
            }
            if let Some(watcher) = state.watcher.take() {
                watcher.abort();
            }
            let pending: Vec<PendingCall> = state.pending.drain().map(|(_, call)| call).collect();
            for call in pending {
                if let Some(index) = call.record {
                    state.calls[index].duration_ms =
                        call.started_at.elapsed().as_secs_f64() * 1000.0;
                }
                call.token.cancel();
            }
            state.unsent.clear();
            let output = std::mem::take(&mut state.output);
            let calls = std::mem::take(&mut state.calls);
            let outcome = match error {
                Some(error) => Err(error),
                None => Ok(CodemodeCompleted {
                    value,
                    store_writes: writes.unwrap_or_default(),
                }),
            };
            (
                CodemodeResult {
                    outcome,
                    output,
                    calls,
                    during,
                },
                state.channel.take(),
            )
        };
        let sender = self.result.clone();
        match channel {
            None => {
                sender.send_replace(Some(result));
            }
            Some(channel) => {
                let stopping = channel.stop();
                tokio::spawn(async move {
                    stopping.await;
                    sender.send_replace(Some(result));
                });
            }
        }
    }
}

/// Runs a tool's future; after cancellation it gets [`TOOL_CANCEL_GRACE`] to finish, then is dropped.
async fn run_tool(
    future: crate::types::ToolFuture,
    token: CancellationToken,
) -> crate::types::ToolResult {
    // A panic in a tool must not leave the script waiting forever.
    let mut handle = tokio::spawn(future);
    let joined = tokio::select! {
        joined = &mut handle => joined,
        _ = token.cancelled() => match tokio::time::timeout(TOOL_CANCEL_GRACE, &mut handle).await {
            Ok(joined) => joined,
            Err(_) => {
                handle.abort();
                return Err("Tool call cancelled".to_string());
            }
        },
    };
    match joined {
        Ok(result) => result,
        Err(error) => Err(format!("Tool failed: {error}")),
    }
}

/// Aborts the execution when the future that waits for it is dropped.
struct AbortOnDrop(Option<Arc<Execution>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(execution) = self.0.take() {
            execution.abort("Execution dropped");
        }
    }
}

/// Tool table, defaults, and in-flight executions; the behavior every sandbox shares. The
/// constructors in [`crate::runtime`] only choose where the VM runs by passing a [`VmLauncher`].
///
/// The script sees `tools.<name>(args)` for every registered tool, `ALL_TOOLS`, the output helpers
/// `text`, `image`, `exit`, and `console.*`, `store`/`load`, and the configured globals; nothing
/// else (no timers, `fetch`, `process`, `require`, modules). Each `execute()` gets its own VM;
/// the sandbox only holds the tool table and defaults. `close()` aborts in-flight executions.
pub struct CodemodeSandbox {
    tools: Mutex<Vec<CodemodeTool>>,
    globals: Vec<CodemodeTool>,
    timeout: Option<Duration>,
    memory_limit_bytes: Option<usize>,
    launcher: Arc<dyn VmLauncher>,
    running: Arc<Mutex<Vec<Arc<Execution>>>>,
    closed: AtomicBool,
}

impl CodemodeSandbox {
    /// A sandbox whose VMs are started by `launcher`. Fails for duplicate tool names and invalid
    /// or reserved global names.
    pub fn with_launcher(
        options: SandboxOptions,
        launcher: Arc<dyn VmLauncher>,
    ) -> Result<Self, SandboxError> {
        let sandbox = Self {
            tools: Mutex::new(Vec::new()),
            globals: Vec::new(),
            timeout: options.timeout,
            memory_limit_bytes: options.memory_limit_bytes,
            launcher,
            running: Arc::new(Mutex::new(Vec::new())),
            closed: AtomicBool::new(false),
        };
        for tool in options.tools {
            sandbox.register_tool(tool)?;
        }
        check_globals(options.globals.iter().map(|g| g.name.as_str()))?;
        Ok(Self {
            globals: options.globals,
            ..sandbox
        })
    }

    /// Fails if a tool with the same name is already registered.
    pub fn register_tool(&self, tool: CodemodeTool) -> Result<(), SandboxError> {
        let mut tools = self.tools.lock().unwrap_or_else(|e| e.into_inner());
        if tools.iter().any(|existing| existing.name == tool.name) {
            return err(format!("Tool \"{}\" is already registered", tool.name));
        }
        tools.push(tool);
        Ok(())
    }

    pub fn unregister_tool(&self, name: &str) -> bool {
        let mut tools = self.tools.lock().unwrap_or_else(|e| e.into_inner());
        let before = tools.len();
        tools.retain(|tool| tool.name != name);
        tools.len() != before
    }

    pub fn tools(&self) -> Vec<CodemodeTool> {
        self.tools.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn globals(&self) -> &[CodemodeTool] {
        &self.globals
    }

    fn track(&self, execution: &Arc<Execution>) {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(execution.clone());
    }

    fn untrack(&self, execution: &Arc<Execution>) {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|running| !Arc::ptr_eq(running, execution));
    }

    /// `code` is an async function body: `return` and top-level `await` work. Script failures
    /// come back as a failed [`CodemodeResult`], never as `Err`; `Err` means the sandbox is
    /// closed. The script can use `store(key, value)` and `load(key)` on `options.store`.
    ///
    /// Dropping the returned future aborts the execution.
    pub async fn execute(
        &self,
        code: &str,
        options: ExecuteOptions,
    ) -> Result<CodemodeResult, SandboxError> {
        if self.closed.load(Ordering::SeqCst) {
            return err("Sandbox is closed");
        }
        let tools = self.tools();
        let timeout = match options.timeout {
            Deadline::Default => self.timeout,
            Deadline::Infinite => None,
            Deadline::After(duration) => Some(duration),
        };
        let execution = Execution::start(ExecutionOptions {
            code: code.to_string(),
            tools: tools
                .iter()
                .map(|tool| CodemodeDeclaredTool {
                    name: tool.name.clone(),
                    js_name: None,
                    description: tool.description.clone(),
                })
                .collect(),
            globals: self
                .globals
                .iter()
                .map(|global| CodemodeDeclaredGlobal {
                    name: global.name.clone(),
                    spread: global.spread,
                })
                .collect(),
            executors: Executors {
                tools: tools.into_iter().map(|t| (t.name.clone(), t)).collect(),
                globals: self
                    .globals
                    .iter()
                    .map(|g| (g.name.clone(), g.clone()))
                    .collect(),
            },
            timeout,
            signal: options.signal,
            memory_limit_bytes: self.memory_limit_bytes,
            store: serialize_store(&options.store),
            deterministic: None,
            control: None,
            launcher: self.launcher.clone(),
        });
        self.track(&execution);
        let mut guard = AbortOnDrop(Some(execution.clone()));
        let result = execution.wait().await;
        guard.0 = None;
        self.untrack(&execution);
        Ok(result)
    }

    /// Run `code` deterministically, with the caller answering its calls: the same script, start
    /// time, seed, tools, globals, and store, answered with the same results in the same `seq`
    /// order, makes the same calls with the same arguments and produces the same output, on any
    /// VM with the same fingerprint. A host can therefore replay it after a restart.
    ///
    /// The sandbox's own tools and globals are not used: the run declares its own, and every
    /// call goes to `options.on_call`. Script failures are results, never errors; abort through
    /// `options.signal` to end the run with an error the script cannot catch.
    ///
    /// Must be called inside a tokio runtime.
    pub fn start(
        &self,
        code: &str,
        options: CodemodeRunOptions,
    ) -> Result<CodemodeRun, SandboxError> {
        if self.closed.load(Ordering::SeqCst) {
            return err("Sandbox is closed");
        }
        if !options.started_at.is_finite() || options.started_at < 0.0 {
            return err("startedAt must be a non-negative number of milliseconds since the epoch");
        }
        let names: HashSet<&str> = options.tools.iter().map(|t| t.name.as_str()).collect();
        if names.len() != options.tools.len() {
            return err("Tool names must be unique");
        }
        let script_names: HashSet<String> = options
            .tools
            .iter()
            .map(|t| {
                t.js_name
                    .clone()
                    .unwrap_or_else(|| to_codemode_identifier(&t.name))
            })
            .collect();
        if script_names.len() != options.tools.len() {
            return err("Tool script names must be unique");
        }
        check_globals(options.globals.iter().map(|g| g.name.as_str()))?;
        let store: Map<String, Value> = options.store.into_iter().collect();
        let execution = Execution::start(ExecutionOptions {
            code: code.to_string(),
            tools: options.tools,
            globals: options.globals,
            executors: Executors::default(),
            timeout: options.timeout,
            signal: options.signal,
            memory_limit_bytes: self.memory_limit_bytes,
            store: serialize_store(&store),
            deterministic: Some(Deterministic {
                started_at: options.started_at,
                seed: options.seed,
            }),
            control: Some(Control {
                on_started: options.on_started,
                on_call: options.on_call,
                on_idle: options.on_idle,
            }),
            launcher: self.launcher.clone(),
        });
        self.track(&execution);
        let running = self.running.clone();
        let tracked = execution.clone();
        tokio::spawn(async move {
            tracked.wait().await;
            running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|other| !Arc::ptr_eq(other, &tracked));
        });
        Ok(CodemodeRun { execution })
    }

    /// Aborts in-flight executions (they resolve with `kind: aborted`) and rejects new ones.
    pub async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let running: Vec<Arc<Execution>> = self
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for execution in &running {
            execution.abort("Sandbox closed");
        }
        for execution in &running {
            execution.wait().await;
        }
    }
}

/// A running [`CodemodeSandbox::start`] execution.
pub struct CodemodeRun {
    execution: Arc<Execution>,
}

impl CodemodeRun {
    /// Waits for the run's result. May be called more than once.
    pub async fn result(&self) -> CodemodeResult {
        self.execution.wait().await
    }

    /// Whether the run has its outcome: the script ended, timed out, or failed, or the run was
    /// aborted. Set when that is decided, before `result` resolves; calls can no longer be
    /// answered. It does not mean the VM has exited.
    pub fn finished(&self) -> bool {
        self.execution.is_finished()
    }

    /// Answer call `id` as result number `seq`. Results are numbered 1, 2, ... without gaps, and
    /// the VM applies them strictly in that order, whatever order they arrive in: after a gap it
    /// waits for the missing number. While it processes this one, its clock reads `now` (ms
    /// since the epoch), or the previous value if `now` is earlier. Fails for a call that is not
    /// waiting for an answer, a `seq` used before, or a `now` that is not finite.
    pub fn deliver(
        &self,
        seq: u64,
        now: f64,
        id: u64,
        outcome: CodemodeOutcome,
    ) -> Result<(), SandboxError> {
        self.execution.deliver(seq, now, id, outcome)
    }
}
