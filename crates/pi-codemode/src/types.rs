//! Public types shared by every sandbox: tools, results, options.

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// A JSON Schema document (`true` and `false` are valid schemas). Only used to render
/// declarations; values are not validated against it.
pub type CodemodeJsonSchema = Value;

/// Passed to every tool call.
#[derive(Debug, Clone)]
pub struct ToolContext {
    /// Cancelled when the script finishes (including unawaited calls), the execution times out,
    /// the caller cancels, or the sandbox is closed.
    pub signal: CancellationToken,
}

/// Caller-side cancellation with an optional reason, the counterpart of `AbortSignal`. Cancelling
/// it ends the execution with `kind: aborted`; the reason becomes the error message.
#[derive(Debug, Clone, Default)]
pub struct AbortSignal {
    token: CancellationToken,
    reason: Arc<Mutex<Option<String>>>,
}

impl AbortSignal {
    pub fn new() -> Self {
        Self::default()
    }

    /// Follows an existing token (for example the agent loop's turn token). The reason stays unset.
    pub fn from_token(token: CancellationToken) -> Self {
        Self {
            token,
            reason: Arc::default(),
        }
    }

    pub fn abort(&self) {
        self.token.cancel();
    }

    /// The first reason wins, like `AbortController.abort(reason)`.
    pub fn abort_with_reason(&self, reason: impl Into<String>) {
        {
            let mut slot = self.reason.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_none() && !self.token.is_cancelled() {
                *slot = Some(reason.into());
            }
        }
        self.token.cancel();
    }

    pub fn is_aborted(&self) -> bool {
        self.token.is_cancelled()
    }

    pub fn reason(&self) -> Option<String> {
        self.reason
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn token(&self) -> &CancellationToken {
        &self.token
    }

    pub async fn cancelled(&self) {
        self.token.cancelled().await;
    }
}

/// What a tool call produces: `Ok(None)` is JavaScript `undefined`, `Err` becomes an `Error`
/// with the same message in the script.
pub type ToolResult = Result<Option<Value>, String>;
pub type ToolFuture = BoxFuture<'static, ToolResult>;
pub type ToolFn = Arc<dyn Fn(Option<Value>, ToolContext) -> ToolFuture + Send + Sync>;

/// A tool or global the script can call.
///
/// The script calls tools as `tools.<id>(args)`, where `<id>` is the name with characters that
/// are not valid in identifiers replaced by `_` (see [`crate::to_codemode_identifier`]), and also
/// as `tools["<name>"](args)`. Globals are called as `<name>(args)` and must be identifiers, or
/// `<namespace>.<member>`, which groups them into a frozen namespace object.
#[derive(Clone)]
pub struct CodemodeTool {
    pub name: String,
    /// Shown as a doc comment in [`crate::render_declarations`], and listed in `ALL_TOOLS` for tools.
    pub description: Option<String>,
    /// Schema of the single argument. Rendered as the parameter type; `unknown` when omitted.
    pub input_schema: Option<CodemodeJsonSchema>,
    /// Schema of the resolved value. Rendered as the promise type; `unknown` when omitted.
    pub output_schema: Option<CodemodeJsonSchema>,
    /// Globals only: `execute` receives all call arguments as a JSON array instead of the first one.
    pub spread: bool,
    /// Globals only: TypeScript parameter list and return type for [`crate::render_declarations`],
    /// for example `(type: string, id?: string): Promise<Model[]>`. Replaces the rendering from
    /// the schemas.
    pub signature: Option<String>,
    /// `args` is whatever the script passed, after a JSON round trip (`None`: `undefined`).
    pub execute: ToolFn,
}

impl std::fmt::Debug for CodemodeTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodemodeTool")
            .field("name", &self.name)
            .field("spread", &self.spread)
            .finish_non_exhaustive()
    }
}

impl CodemodeTool {
    /// A tool whose `execute` is asynchronous. The closure itself runs at the moment the call
    /// reaches the host, in the order the script made its calls; only the returned future
    /// runs concurrently.
    pub fn new<F, Fut>(name: impl Into<String>, execute: F) -> Self
    where
        F: Fn(Option<Value>, ToolContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ToolResult> + Send + 'static,
    {
        Self {
            name: name.into(),
            description: None,
            input_schema: None,
            output_schema: None,
            spread: false,
            signature: None,
            execute: Arc::new(move |args, context| Box::pin(execute(args, context))),
        }
    }

    /// A tool that answers immediately.
    pub fn sync<F>(name: impl Into<String>, execute: F) -> Self
    where
        F: Fn(Option<Value>) -> ToolResult + Send + Sync + 'static,
    {
        Self::new(name, move |args, _| std::future::ready(execute(args)))
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn with_input_schema(mut self, schema: CodemodeJsonSchema) -> Self {
        self.input_schema = Some(schema);
        self
    }

    pub fn with_output_schema(mut self, schema: CodemodeJsonSchema) -> Self {
        self.output_schema = Some(schema);
        self
    }

    pub fn with_spread(mut self, spread: bool) -> Self {
        self.spread = spread;
        self
    }

    pub fn with_signature(mut self, signature: impl Into<String>) -> Self {
        self.signature = Some(signature.into());
        self
    }
}

/// One item of the script's output, in the order the script produced it: `text()` and `console.*`
/// produce text items, with `console: true` for `console.*`, and `image()` image items. `data` is base64.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum CodemodeOutputItem {
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        console: bool,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodemodeCallStatus {
    Ok,
    Error,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodemodeCall {
    pub name: String,
    pub status: CodemodeCallStatus,
    pub duration_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodemodeErrorKind {
    /// The script threw or failed to parse. `name` and `stack` come from the script's error.
    Script,
    /// The overall deadline expired, or a VM on the calling thread used up its interrupt budget.
    /// The execution ended and the VM was asked to stop; a remote VM may still be computing.
    Timeout,
    /// The caller's signal fired or the sandbox was closed. The execution ended and the VM was
    /// asked to stop.
    Aborted,
    /// The VM or its transport failed outside the script's control (for example a panic of the VM
    /// thread, or a remote sandbox that failed).
    Sandbox,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodemodeError {
    pub kind: CodemodeErrorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
}

impl CodemodeError {
    pub fn new(kind: CodemodeErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            name: None,
            message: message.into(),
            stack: None,
        }
    }
}

impl std::fmt::Display for CodemodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CodemodeError {}

/// Keys the script changed with `store()`. Only successful executions report writes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CodemodeStoreWrites {
    pub set: Map<String, Value>,
    /// Keys stored as `undefined`.
    pub delete: Vec<String>,
}

/// In a [`crate::CodemodeSandbox::start`] run that the script itself ended (it returned, threw, or
/// exited): the result being processed when it did, 0 for its first run, and the calls issued by then.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodemodeDuring {
    pub seq: u64,
    pub issued: u64,
}

/// What a successful execution produced.
#[derive(Debug, Clone, PartialEq)]
pub struct CodemodeCompleted {
    /// The script's return value after a JSON round trip; `None` for `undefined` and for `exit()`.
    pub value: Option<Value>,
    pub store_writes: CodemodeStoreWrites,
}

/// `output` is kept for failed executions too, up to the failure.
#[derive(Debug, Clone, PartialEq)]
pub struct CodemodeResult {
    pub outcome: Result<CodemodeCompleted, CodemodeError>,
    pub output: Vec<CodemodeOutputItem>,
    pub calls: Vec<CodemodeCall>,
    pub during: Option<CodemodeDuring>,
}

impl CodemodeResult {
    pub fn is_ok(&self) -> bool {
        self.outcome.is_ok()
    }

    /// The return value of a successful execution.
    pub fn value(&self) -> Option<&Value> {
        self.outcome.as_ref().ok().and_then(|ok| ok.value.as_ref())
    }

    pub fn error(&self) -> Option<&CodemodeError> {
        self.outcome.as_ref().err()
    }

    pub fn store_writes(&self) -> Option<&CodemodeStoreWrites> {
        self.outcome.as_ref().ok().map(|ok| &ok.store_writes)
    }
}

/// Per-execution deadline selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Deadline {
    /// The sandbox default (`SandboxOptions::timeout`).
    #[default]
    Default,
    /// No deadline: the execution only ends when the script settles or is cancelled.
    Infinite,
    After(Duration),
}

/// Default overall deadline per execution: 300 seconds.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(300);

/// Options every sandbox accepts, wherever its VM runs.
#[derive(Clone)]
pub struct SandboxOptions {
    pub tools: Vec<CodemodeTool>,
    /// Functions exposed as top-level identifiers instead of on `tools`, for host helpers such as
    /// attaching an image to the result. They behave like tools (JSON round trip, promise result)
    /// but are not recorded in `result.calls`. Names must be identifiers (or `ns.member`) and may
    /// not shadow the built-in globals (`tools`, `ALL_TOOLS`, `console`, `text`, `image`, `exit`,
    /// `store`, `load`).
    pub globals: Vec<CodemodeTool>,
    /// Overall deadline per execution, including time spent in tools. `None` disables the
    /// deadline. Default: 300 seconds.
    pub timeout: Option<Duration>,
    /// Maximum memory the QuickJS VM may allocate. Allocations beyond it fail inside the script as
    /// `InternalError: out of memory`. Default: no limit.
    pub memory_limit_bytes: Option<usize>,
}

impl Default for SandboxOptions {
    fn default() -> Self {
        Self {
            tools: Vec::new(),
            globals: Vec::new(),
            timeout: Some(DEFAULT_TIMEOUT),
            memory_limit_bytes: None,
        }
    }
}

#[derive(Clone, Default)]
pub struct ExecuteOptions {
    /// Aborting it ends the execution with `kind: aborted`.
    pub signal: Option<AbortSignal>,
    /// Overrides the sandbox default for this execution.
    pub timeout: Deadline,
    /// Values the script reads with `load(key)`. The script's own `store()` calls come back as
    /// `result.store_writes`; persisting them is up to the caller.
    pub store: Map<String, Value>,
}

/// A call the script made in a [`crate::CodemodeSandbox::start`] run, answered with
/// [`crate::CodemodeRun::deliver`].
#[derive(Debug, Clone, PartialEq)]
pub struct CodemodeHostCall {
    /// The VM's own number for the call, 1, 2, ... in the order the script made its calls.
    pub id: u64,
    pub target: CallTarget,
    pub name: String,
    /// What the script passed, after a JSON round trip; for spread globals the argument list.
    pub args: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CallTarget {
    Tool,
    Global,
}

/// A tool as a `start()` run's script sees it: `tools.<js_name>` and its `ALL_TOOLS` entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodemodeDeclaredTool {
    pub name: String,
    /// The identifier the script uses. Default: `to_codemode_identifier(name)`. A host that replays
    /// a run passes the one the run started with, so a changed mapping cannot rename a tool under a
    /// resumed script.
    pub js_name: Option<String>,
    pub description: Option<String>,
}

/// A global as a `start()` run's script sees it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodemodeDeclaredGlobal {
    pub name: String,
    pub spread: bool,
}

/// A call's answer. A rejection becomes an `Error` with `message` in the script, carrying the own
/// properties of `properties` (a JSON object; `name`, `message`, and `stack` are ignored).
#[derive(Debug, Clone, PartialEq)]
pub enum CodemodeOutcome {
    Ok(Option<Value>),
    Err {
        message: String,
        properties: Option<Value>,
    },
}

pub type OnStarted = Arc<dyn Fn(String) + Send + Sync>;
pub type OnCall = Arc<dyn Fn(CodemodeHostCall) + Send + Sync>;
pub type OnIdle = Arc<dyn Fn(u64, u64) + Send + Sync>;

/// Options of a deterministic [`crate::CodemodeSandbox::start`] run.
#[derive(Clone)]
pub struct CodemodeRunOptions {
    /// The VM clock's start, in ms since the epoch.
    pub started_at: f64,
    /// Seeds `Math.random()`.
    pub seed: u32,
    pub tools: Vec<CodemodeDeclaredTool>,
    pub globals: Vec<CodemodeDeclaredGlobal>,
    pub store: BTreeMap<String, Value>,
    pub signal: Option<AbortSignal>,
    /// Deadline of this run. Default: none (not the sandbox's default).
    pub timeout: Option<Duration>,
    /// The VM's fingerprint, before the script runs and before any of its calls.
    pub on_started: Option<OnStarted>,
    /// The script made a call. Answer it with `CodemodeRun::deliver`, now or later.
    pub on_call: OnCall,
    /// The VM processed result `seq` (0: the script's first run, before any result) and waits
    /// again, having issued `issued` calls in total.
    pub on_idle: Option<OnIdle>,
}

impl CodemodeRunOptions {
    pub fn new(started_at: f64, seed: u32, on_call: OnCall) -> Self {
        Self {
            started_at,
            seed,
            tools: Vec::new(),
            globals: Vec::new(),
            store: BTreeMap::new(),
            signal: None,
            timeout: None,
            on_started: None,
            on_call,
            on_idle: None,
        }
    }
}
