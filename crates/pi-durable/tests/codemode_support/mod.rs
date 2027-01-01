//! Shared helpers of the `codemode_*` tests: a chat with the code mode tool and test tools (port of `codemodeChat` in
//! `test/codemode.test.ts`), restart helpers, and an environment with hooks (the TypeScript tests subclass
//! `NodeExecutionEnv`).
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use futures::future::BoxFuture;
use parking_lot::Mutex;
use pi_chord::context::Context;
use pi_codemode::{CodemodeRun, CodemodeSandbox, HostOptions, SandboxOptions};
use pi_durable::codemode::{
    create_codemode_extension, create_codemode_tool, CodemodeGlobal, CodemodeNamespace,
    CodemodeToolOptions, EnvHandle,
};
use pi_durable::env::local::{LocalEnv, LocalEnvOptions};
use pi_durable::env::{
    BinaryReader, CreateDirOptions, DirReader, ExecutionError, FileContent, FileError, FileInfo,
    FileListing, FileSystem, FileWatcher, ListFilesOptions, RemoveOptions, Shell, ShellCommand,
    ShellExecOptions, ShellExecResult, TempFileOptions, TextLineReader, WatchCallback, WatchTarget,
};
use pi_durable::harness::{
    AgentChange, Change, ExecutionEnv, Extension, Harness, HarnessOptions, ModelRef, Models,
    SubmissionDraft, ToolExecutionApi, ToolExecutionResult, ToolRegistration,
};
use pi_durable::ids::TaskId;
use pi_durable::storage::MemoryStorage;
use pi_durable::types::{EntryRecord, TaskQuery};
use pi_durable::{Error, Result};
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::harness_support::{assistant, assistant_calls, ctx, setup, Setup};
use crate::support::ControlledStorage;

pub const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

/// A tool with the `text` and `id` parameters of the TypeScript tests.
pub fn tool<F, Fut>(name: &str, replay_safe: bool, execute: F) -> ToolRegistration
where
    F: Fn(serde_json::Map<String, Value>, ToolExecutionApi, Context) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<ToolExecutionResult>> + Send + 'static,
{
    let mut tool = ToolRegistration::new(
        name,
        name,
        json!({"type": "object", "properties": {"text": {"type": "string"}, "id": {"type": "number"}}}),
        execute,
    );
    tool.replay = Some(if replay_safe {
        pi_durable::harness::Replay::Safe
    } else {
        pi_durable::harness::Replay::Unsafe
    });
    tool
}

pub fn add_tool(setup: &Setup, tool: ToolRegistration) {
    let name = format!("test-{}", tool.name);
    setup
        .registry
        .install(Extension::new(name).with_tool(tool))
        .expect("install tool");
}

/// A deferred value: `reached()` is set once and awaited any number of times.
#[derive(Clone)]
pub struct Signal(Arc<watch::Sender<bool>>);

impl Signal {
    pub fn new() -> Signal {
        Signal(Arc::new(watch::channel(false).0))
    }
    pub fn set(&self) {
        self.0.send_replace(true);
    }
    pub fn reset(&self) {
        self.0.send_replace(false);
    }
    pub fn is_set(&self) -> bool {
        *self.0.borrow()
    }
    pub async fn wait(&self) {
        let mut receiver = self.0.subscribe();
        let _ = receiver.wait_for(|set| *set).await;
    }
}

pub struct Holds {
    pub block: AtomicBool,
    pub reached: Signal,
    pub runs: AtomicUsize,
}

pub struct Pauses {
    pub block: AtomicBool,
    pub reached: Signal,
}

pub struct Slows {
    gates: Mutex<BTreeMap<u64, Signal>>,
    pub finished: Mutex<Vec<u64>>,
}

impl Slows {
    pub fn gate(&self, id: u64) -> Signal {
        self.gates
            .lock()
            .entry(id)
            .or_insert_with(Signal::new)
            .clone()
    }
    pub fn release(&self, id: u64) {
        self.gate(id).set();
    }
}

type StartHook = Arc<dyn Fn(Arc<CodemodeRun>) + Send + Sync>;

pub struct Chat {
    pub setup: Setup,
    pub sandbox: Arc<CodemodeSandbox>,
    pub starts: Arc<AtomicUsize>,
    pub on_start: Arc<Mutex<Option<StartHook>>>,
    pub echo: Arc<Mutex<BTreeMap<String, usize>>>,
    pub holds: Arc<Holds>,
    pub pauses: Arc<Pauses>,
    pub slows: Arc<Slows>,
}

impl Chat {
    pub fn echo_counts(&self) -> BTreeMap<String, usize> {
        self.echo.lock().clone()
    }
    pub fn starts(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }
    pub fn runs(&self) -> usize {
        self.holds.runs.load(Ordering::SeqCst)
    }
}

pub fn new_sandbox() -> Arc<CodemodeSandbox> {
    let options = SandboxOptions {
        memory_limit_bytes: Some(64 * 1024 * 1024),
        ..Default::default()
    };
    Arc::new(CodemodeSandbox::host(options, HostOptions::default()).expect("sandbox"))
}

pub fn text_result(text: impl Into<String>) -> Result<ToolExecutionResult> {
    Ok(ToolExecutionResult::text(text))
}

/// A chat with the code mode tool and test tools:
/// - `echo` returns `echo <text>` and counts its runs by text;
/// - `hold` (replay-safe) waits for the abort signal while `holds.block` is set, then returns `held <id>`;
/// - `pause` likewise, with `pauses`;
/// - `slow` returns `slow <id>` once `slows.release(id)` was called.
pub fn codemode_chat(globals: Vec<CodemodeGlobal>, namespaces: Vec<CodemodeNamespace>) -> Chat {
    let setup = setup();
    let sandbox = new_sandbox();
    let starts = Arc::new(AtomicUsize::new(0));
    let on_start: Arc<Mutex<Option<StartHook>>> = Arc::new(Mutex::new(None));
    let mut options = CodemodeToolOptions::new(sandbox.clone()).with_namespaces(namespaces);
    for global in globals {
        options = options.with_global(global);
    }
    let (starts_hook, on_start_hook) = (starts.clone(), on_start.clone());
    options = options.with_run_started(move |run| {
        starts_hook.fetch_add(1, Ordering::SeqCst);
        let hook = on_start_hook.lock().clone();
        if let Some(hook) = hook {
            hook(run);
        }
    });
    add_tool_extension(&setup, create_codemode_tool(options));
    let echo: Arc<Mutex<BTreeMap<String, usize>>> = Arc::default();
    let echo_runs = echo.clone();
    add_tool(
        &setup,
        tool("echo", false, move |args, _, _| {
            let echo_runs = echo_runs.clone();
            async move {
                let text = args
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                *echo_runs.lock().entry(text.clone()).or_insert(0) += 1;
                text_result(format!("echo {text}"))
            }
        }),
    );
    let holds = Arc::new(Holds {
        block: AtomicBool::new(true),
        reached: Signal::new(),
        runs: AtomicUsize::new(0),
    });
    let hold_state = holds.clone();
    add_tool(
        &setup,
        tool("hold", true, move |args, _, context| {
            let holds = hold_state.clone();
            async move {
                holds.runs.fetch_add(1, Ordering::SeqCst);
                if holds.block.load(Ordering::SeqCst) {
                    holds.reached.set();
                    if let Some(signal) = context.abort_signal() {
                        signal.wait().await;
                    }
                }
                let id = args.get("id").map(|id| id.to_string()).unwrap_or_default();
                text_result(format!("held {id}"))
            }
        }),
    );
    let pauses = Arc::new(Pauses {
        block: AtomicBool::new(true),
        reached: Signal::new(),
    });
    let pause_state = pauses.clone();
    add_tool(
        &setup,
        tool("pause", true, move |_, _, context| {
            let pauses = pause_state.clone();
            async move {
                if pauses.block.load(Ordering::SeqCst) {
                    pauses.reached.set();
                    if let Some(signal) = context.abort_signal() {
                        signal.wait().await;
                    }
                }
                text_result("paused")
            }
        }),
    );
    let slows = Arc::new(Slows {
        gates: Mutex::default(),
        finished: Mutex::default(),
    });
    let slow_state = slows.clone();
    add_tool(
        &setup,
        tool("slow", false, move |args, _, _| {
            let slows = slow_state.clone();
            async move {
                let id = args.get("id").and_then(Value::as_u64).unwrap_or(0);
                slows.gate(id).wait().await;
                slows.finished.lock().push(id);
                text_result(format!("slow {id}"))
            }
        }),
    );
    Chat {
        setup,
        sandbox,
        starts,
        on_start,
        echo,
        holds,
        pauses,
        slows,
    }
}

pub fn add_tool_extension(setup: &Setup, tool: ToolRegistration) {
    setup
        .registry
        .install(Extension::new("codemode").with_tool(tool))
        .expect("install codemode");
}

/// Install the whole code mode extension instead (tool, internal model tools, section).
pub fn install_extension(setup: &Setup, options: CodemodeToolOptions) {
    setup
        .registry
        .install(create_codemode_extension(options))
        .expect("install codemode extension");
}

/// A model message that calls the code mode tool with `code`.
pub fn script(code: &str) -> Value {
    assistant_calls("", &[("s1", "codemode", json!({"code": code}))])
}

pub fn done() -> Value {
    assistant("done")
}

/// Open a Harness over `storage` with the root conversation using the faux model; `env` builds the environment.
pub async fn open_with(
    storage: Arc<ControlledStorage>,
    setup: &Setup,
    env: Option<Arc<dyn pi_durable::env::ExecutionEnv>>,
) -> (Harness, pi_durable::harness::Conversation) {
    let models: Models = setup.faux.clone();
    let settings = setup.settings.clone();
    let reports = setup.reports.clone();
    let mut options = HarnessOptions::new(models, setup.registry.clone());
    options.settings = Some(Arc::new(move || settings.lock().clone()));
    options.on_report = Some(Arc::new(move |error: &Error| {
        reports.lock().push(error.to_string())
    }));
    if let Some(env) = env {
        options.env = Some(Arc::new(move |_target, _context| {
            let env = env.clone();
            Box::pin(async move { Ok(Some(Arc::new(EnvHandle(env)) as Arc<dyn ExecutionEnv>)) })
        }));
    }
    let harness = Harness::open(storage, options, ctx())
        .await
        .expect("open harness");
    let root = harness
        .root(
            Some(AgentChange {
                model: Change::Set(ModelRef::new("faux", "faux")),
                ..Default::default()
            }),
            ctx(),
        )
        .await
        .expect("root");
    (harness, root)
}

pub fn storage() -> Arc<ControlledStorage> {
    ControlledStorage::new()
}

/// The `pi.tool` task of the code mode call (the model-issued one).
pub async fn script_task(harness: &Harness) -> TaskId {
    nested_and_model(harness)
        .await
        .0
        .expect("a model-issued tool task")
}

pub async fn nested_count(harness: &Harness) -> usize {
    nested_and_model(harness).await.1.len()
}

pub async fn nested_tasks(harness: &Harness) -> Vec<pi_durable::types::TaskRecord> {
    nested_and_model(harness).await.1
}

async fn nested_and_model(
    harness: &Harness,
) -> (Option<TaskId>, Vec<pi_durable::types::TaskRecord>) {
    let query = TaskQuery {
        kind: Some("pi.tool".into()),
        ..Default::default()
    };
    let tasks = harness
        .commit(
            move |tx| async move { Ok(tx.scan_tasks(&query, 100, None).await?.items) },
            ctx(),
        )
        .await
        .expect("scan tasks");
    let model = tasks
        .iter()
        .find(|task| task.input["kind"] == "model")
        .map(|task| task.id);
    let nested = tasks
        .into_iter()
        .filter(|task| task.input["kind"] == "nested")
        .collect();
    (model, nested)
}

/// The text of a tool-result message, without the "Script completed" header and its wall time.
pub fn message_text(message: &Value) -> String {
    let joined: String = message["content"]
        .as_array()
        .map(|blocks| {
            blocks
                .iter()
                .map(|block| block["text"].as_str().unwrap_or(""))
                .collect()
        })
        .unwrap_or_default();
    strip_header(&joined)
}

pub fn strip_header(text: &str) -> String {
    for header in ["Script completed\nWall time ", "Script failed\nWall time "] {
        if let Some(rest) = text.strip_prefix(header) {
            if let Some(index) = rest.find(" seconds\nOutput:\n") {
                return rest[index + " seconds\nOutput:\n".len()..].to_owned();
            }
        }
    }
    text.to_owned()
}

pub struct ResultText {
    pub text: String,
    pub is_error: bool,
}

pub fn result_message(entries: &[EntryRecord]) -> Value {
    entries
        .iter()
        .find(|entry| entry.kind == "pi.tool-result")
        .expect("a tool result")
        .model
        .as_ref()
        .unwrap()[0]
        .clone()
}

/// The code mode call's result text.
pub async fn result_text(root: &pi_durable::harness::Conversation) -> ResultText {
    let message = result_message(&crate::harness_support::all_entries(root).await);
    ResultText {
        text: message_text(&message),
        is_error: message["isError"].as_bool().unwrap_or(false),
    }
}

pub type RestartStep = Box<dyn FnOnce(Harness, TaskId) -> BoxFuture<'static, ()> + Send>;

pub fn noop() -> RestartStep {
    Box::new(|_, _| Box::pin(async {}))
}

pub fn step<F, Fut>(f: F) -> RestartStep
where
    F: FnOnce(Harness, TaskId) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    Box::new(move |harness, task| Box::pin(f(harness, task)))
}

pub struct Restarted {
    pub harness: Harness,
    pub root: pi_durable::harness::Conversation,
    pub result: ResultText,
}

/// Run `code` until `holds.reached`, close the Harness (a restart), let `between` change the stored state, then reopen
/// with `hold` no longer blocking and wait for the answer. `before_close` runs before the close.
pub async fn restart(
    chat: &Chat,
    code: &str,
    between: RestartStep,
    before_close: RestartStep,
) -> Restarted {
    let storage = storage();
    chat.setup.faux.respond([script(code), done()]);
    let (harness, root) = open_with(storage.clone(), &chat.setup, None).await;
    harness.resume().unwrap();
    let id = root
        .submit(SubmissionDraft::input("go"), ctx())
        .await
        .unwrap()
        .id;
    chat.holds.reached.wait().await;
    before_close(harness.clone(), script_task(&harness).await).await;
    harness.close(ctx()).await.unwrap();
    chat.holds.block.store(false, Ordering::SeqCst);
    storage.reopen();
    let (harness, root) = open_with(storage.clone(), &chat.setup, None).await;
    between(harness.clone(), script_task(&harness).await).await;
    harness.resume().unwrap();
    let settled = harness
        .submission(id, ctx())
        .await
        .unwrap()
        .unwrap()
        .wait(ctx())
        .await
        .unwrap();
    assert_eq!(settled.status, pi_durable::types::SubmissionStatus::Done);
    let result = result_text(&root).await;
    Restarted {
        harness,
        root,
        result,
    }
}

pub async fn wait_until<F, Fut>(check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    crate::harness_support::wait_for(check).await
}

pub fn memory_storage() -> Arc<MemoryStorage> {
    Arc::new(MemoryStorage::new())
}

/// A local environment whose calls tests can hook.
pub struct HookedEnv {
    pub inner: LocalEnv,
    /// Runs after each `write_file`, with the path; may never return (a crash).
    pub after_write: Option<Arc<dyn Fn(String, Context) -> BoxFuture<'static, ()> + Send + Sync>>,
    /// Runs before each `create_temp_dir`.
    pub before_temp_dir: Option<Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>>,
}

impl HookedEnv {
    /// An environment working in `directory`, with its temporary directories there too.
    pub fn new(directory: &std::path::Path) -> HookedEnv {
        let mut options = LocalEnvOptions::new(directory.to_string_lossy().into_owned());
        options.temp_dir = Some(directory.to_path_buf());
        HookedEnv {
            inner: LocalEnv::new(options),
            after_write: None,
            before_temp_dir: None,
        }
    }
}

#[async_trait]
impl Shell for HookedEnv {
    async fn exec(
        &self,
        command: &ShellCommand,
        options: &ShellExecOptions,
        context: &Context,
    ) -> std::result::Result<ShellExecResult, ExecutionError> {
        Shell::exec(&self.inner, command, options, context).await
    }
    async fn cleanup(&self, context: &Context) {
        Shell::cleanup(&self.inner, context).await
    }
}

type FileResult<T> = std::result::Result<T, FileError>;

#[async_trait]
impl FileSystem for HookedEnv {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn cwd(&self) -> String {
        self.inner.cwd()
    }
    async fn absolute_path(&self, path: &str, context: &Context) -> FileResult<String> {
        self.inner.absolute_path(path, context).await
    }
    async fn join_path(&self, parts: &[String], context: &Context) -> FileResult<String> {
        self.inner.join_path(parts, context).await
    }
    async fn read_text_file(&self, path: &str, context: &Context) -> FileResult<String> {
        self.inner.read_text_file(path, context).await
    }
    async fn open_text_line_reader(
        &self,
        path: &str,
        context: &Context,
    ) -> FileResult<Box<dyn TextLineReader>> {
        self.inner.open_text_line_reader(path, context).await
    }
    async fn read_text_lines(
        &self,
        path: &str,
        max_lines: Option<usize>,
        context: &Context,
    ) -> FileResult<Vec<String>> {
        self.inner.read_text_lines(path, max_lines, context).await
    }
    async fn read_binary_file(&self, path: &str, context: &Context) -> FileResult<Vec<u8>> {
        self.inner.read_binary_file(path, context).await
    }
    async fn open_binary_reader(
        &self,
        path: &str,
        no_follow: bool,
        context: &Context,
    ) -> FileResult<Arc<dyn BinaryReader>> {
        self.inner
            .open_binary_reader(path, no_follow, context)
            .await
    }
    async fn write_file(
        &self,
        path: &str,
        content: FileContent,
        context: &Context,
    ) -> FileResult<()> {
        let result = self.inner.write_file(path, content, context).await;
        if let Some(hook) = &self.after_write {
            hook(path.to_owned(), context.clone()).await;
        }
        result
    }
    async fn append_file(
        &self,
        path: &str,
        content: FileContent,
        context: &Context,
    ) -> FileResult<()> {
        self.inner.append_file(path, content, context).await
    }
    async fn truncate_file(&self, path: &str, size: u64, context: &Context) -> FileResult<()> {
        self.inner.truncate_file(path, size, context).await
    }
    async fn flush_file(&self, path: &str, context: &Context) -> FileResult<()> {
        self.inner.flush_file(path, context).await
    }
    async fn rename_file(
        &self,
        source: &str,
        destination: &str,
        context: &Context,
    ) -> FileResult<()> {
        self.inner.rename_file(source, destination, context).await
    }
    async fn file_info(&self, path: &str, context: &Context) -> FileResult<FileInfo> {
        self.inner.file_info(path, context).await
    }
    async fn list_dir(&self, path: &str, context: &Context) -> FileResult<Vec<FileInfo>> {
        self.inner.list_dir(path, context).await
    }
    async fn list_files(
        &self,
        path: &str,
        options: &ListFilesOptions,
        context: &Context,
    ) -> FileResult<FileListing> {
        self.inner.list_files(path, options, context).await
    }
    async fn open_dir_reader(
        &self,
        path: &str,
        context: &Context,
    ) -> FileResult<Box<dyn DirReader>> {
        self.inner.open_dir_reader(path, context).await
    }
    async fn watch(
        &self,
        targets: &[WatchTarget],
        on_change: WatchCallback,
        context: &Context,
    ) -> FileResult<Box<dyn FileWatcher>> {
        self.inner.watch(targets, on_change, context).await
    }
    async fn canonical_path(&self, path: &str, context: &Context) -> FileResult<String> {
        self.inner.canonical_path(path, context).await
    }
    async fn exists(&self, path: &str, context: &Context) -> FileResult<bool> {
        self.inner.exists(path, context).await
    }
    async fn create_dir(
        &self,
        path: &str,
        options: CreateDirOptions,
        context: &Context,
    ) -> FileResult<()> {
        self.inner.create_dir(path, options, context).await
    }
    async fn remove(
        &self,
        path: &str,
        options: RemoveOptions,
        context: &Context,
    ) -> FileResult<()> {
        self.inner.remove(path, options, context).await
    }
    async fn create_temp_dir(&self, prefix: Option<&str>, context: &Context) -> FileResult<String> {
        if let Some(hook) = &self.before_temp_dir {
            hook().await;
        }
        self.inner.create_temp_dir(prefix, context).await
    }
    async fn create_temp_file(
        &self,
        options: &TempFileOptions,
        context: &Context,
    ) -> FileResult<String> {
        self.inner.create_temp_file(options, context).await
    }
    async fn cleanup(&self, context: &Context) {
        FileSystem::cleanup(&self.inner, context).await
    }
}
