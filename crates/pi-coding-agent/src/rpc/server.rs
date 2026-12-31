//! RPC server: stdin line loop, method dispatch, stdout event pump.
//!
//! The server owns two directions:
//!
//! * **stdin** is read one line at a time. Each line is a JSON-RPC
//!   request or notification; blank lines are ignored so a caller can
//!   safely send a trailing newline. Reading continues while a turn is
//!   in flight — that is what makes `abort` possible.
//! * **stdout** gets exactly one JSON object per line: a [`Response`] for
//!   every request, and a `Notification` for every agent event. Every
//!   write flushes immediately. Diagnostics go to stderr.
//!
//! Concurrency model: one turn at a time. A second `prompt` while a turn
//! is in flight is rejected with `-32000` (`busy`) rather than queued —
//! see [`run_rpc_server`] for the rationale. `abort` is a no-op when no
//! turn is running. stdin EOF lets the in-flight turn drain, then exits 0.
//!
//! Cancellation is turn-level: the Rust agent core does not expose a
//! cancellation token yet (Stage 10 wires that through to tool
//! execution), so `abort` sets a flag *and* aborts the owning task at its
//! next await point. The `tokio::sync::Mutex` guard around the agent is
//! released when the task is dropped, so the next turn can start.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pi_agent_core::{
    Agent, AgentEvent, AgentOptions, AgentQueues, RetryControl, RetryPolicy as AgentRetryPolicy,
    ThinkingLevel,
};
use pi_ai::models::Models;
use pi_protocol::{
    Content, ExtensionEvent, ExtensionStreamingBehavior, InputSource, Message, Model, ProviderId,
    Role, SessionShutdownReason, StopReason, Usage,
};
use serde::Deserialize;
use serde_json::{json, Value};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Stdout};
use tokio::sync::{mpsc, Mutex as AsyncMutex};
use tokio::task::AbortHandle;

use super::envelope::{self, Command, Dialect};
use super::error::JsonRpcError;
use super::events::agent_event_to_json;
use super::extension_ui::RpcExtensionUi;
use super::protocol::{parse_incoming, Incoming, Response, JSONRPC_VERSION};
use super::{RpcOutcome, RpcServerOptions};
use crate::agent_session::compaction::{self, CompactionEnv};
use crate::agent_session::run::{run_prompt, RunConfig};
use crate::commands::tree::CreatedSession;
use crate::compaction::CompactionSettings;
use crate::extensions::input_event::InputEventOutcome;
use crate::extensions::lifecycle::{ExtensionLifecycleHooks, UiPromptObserver};
use crate::extensions::wiring::ExtensionRuntime;
use crate::prompt_templates::{expand_prompt_template, PromptTemplate};
use crate::session_store::{self, StorageKind};
use crate::skills::Skill;
use pi_ai::stream::SharedStreamFn;
use std::path::{Path, PathBuf};

/// Errors that terminate the RPC server.
#[derive(Debug, Error)]
pub enum RpcServerError {
    /// An I/O operation failed for a reason other than the consumer
    /// going away.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// stdout was closed by the consumer (`EPIPE` / reset). Treated as a
    /// clean shutdown — the server must never panic on a broken pipe.
    #[error("stdout closed")]
    Disconnected,
}

impl RpcServerError {
    /// Classify a stdout write failure. Broken-pipe style errors become
    /// [`RpcServerError::Disconnected`].
    fn from_stdout(err: std::io::Error) -> Self {
        use std::io::ErrorKind;
        match err.kind() {
            ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted => {
                Self::Disconnected
            }
            _ => Self::Io(err),
        }
    }
}

/// Run the RPC server until stdin reaches EOF (or stdout closes).
///
/// A normal EOF shutdown — the in-flight turn (if any) is drained so its
/// events reach stdout before the process exits — returns `Ok`.
pub async fn run_rpc_server(options: RpcServerOptions) -> Result<RpcOutcome, RpcServerError> {
    run_rpc_server_with_session(options, RpcStartupSession::default()).await
}

/// The session the server starts on, chosen by the CLI session flags
/// (`--continue`, `--session`, `--fork`, `--session-id`, `--name`).
#[derive(Debug, Clone, Default)]
pub struct RpcStartupSession {
    /// Existing session file to attach instead of minting a fresh one.
    pub attach: Option<PathBuf>,
    /// Display name recorded on the session at startup (`--name`).
    pub name: Option<String>,
}

/// [`run_rpc_server`] starting on `startup` instead of a fresh session.
pub async fn run_rpc_server_with_session(
    options: RpcServerOptions,
    startup: RpcStartupSession,
) -> Result<RpcOutcome, RpcServerError> {
    match run_inner(options, startup).await {
        Err(RpcServerError::Disconnected) => Ok(RpcOutcome::default()),
        other => other,
    }
}

async fn run_inner(
    mut options: RpcServerOptions,
    startup: RpcStartupSession,
) -> Result<RpcOutcome, RpcServerError> {
    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<TurnFinished>();
    let mut lines = BufReader::new(tokio::io::stdin()).lines();

    // Dialect detection. The first non-blank line decides which protocol
    // the rest of the session speaks: `"jsonrpc": "2.0"` selects strict
    // JSON-RPC 2.0, anything else selects upstream's command/response
    // envelope. Doing it here — before the server exists — means the
    // writer the turn task captures is already framed correctly.
    let mut pending: Option<String> = None;
    let mut eof = false;
    let dialect = loop {
        match lines.next_line().await {
            Ok(Some(line)) if line.trim().is_empty() => continue,
            Ok(Some(line)) => {
                let dialect = envelope::detect(&line);
                pending = Some(line);
                break dialect;
            }
            // EOF before a single command: nothing to answer, and the
            // documented default dialect keeps the empty case uniform.
            Ok(None) => {
                eof = true;
                break Dialect::JsonRpc;
            }
            Err(err) => {
                eprintln!("pi: rpc: stdin read error: {err}");
                eof = true;
                break Dialect::JsonRpc;
            }
        }
    };

    // Attaching an existing session: keep the constructor from minting a
    // fresh (and then orphaned) file, and restore the directory after.
    let attach_dir = startup
        .attach
        .as_ref()
        .and_then(|_| options.session_dir.take());
    let mut server = Server::with_dialect(options, done_tx, dialect);
    let mut internal_rx = server
        .internal_rx
        .take()
        .expect("internal channel is taken exactly once");
    if let Some(path) = startup.attach.as_deref() {
        server.session_dir = attach_dir;
        if let Err(err) = server.attach_startup_session(path).await {
            eprintln!("pi: rpc: {err}");
        }
    }
    server.sync_environment();
    if let Some(name) = startup.name.as_deref() {
        if let Some(path) = server.session_path.clone() {
            if let Err(err) = session_store::set_session_name(&path, &server.session_id, name) {
                eprintln!("pi: rpc: could not record the session name: {err}");
            }
        }
    }

    // stdin is read on its own task. An extension dialog suspends whatever
    // awaits it — a turn, an extension command, a `session_before_*`
    // handler the main loop is dispatching — and its answer arrives as a
    // stdin line. Resolving `extension_ui_response` lines here, rather
    // than in the main loop, is what keeps that answer reachable while the
    // main loop itself is the one waiting.
    let mut line_rx = spawn_stdin_reader(lines, eof, server.extension_ui.clone());

    if let Some(line) = pending {
        server.handle_line(&line).await?;
        if server.shared.write_failed() {
            return Err(RpcServerError::Disconnected);
        }
    }

    loop {
        let line = tokio::select! {
            biased;
            // A finished turn first: it frees the slot and writes the
            // deferred `prompt` response.
            finished = done_rx.recv(), if server.current.is_some() => {
                server.handle_done(finished).await?;
                // What extension handlers recorded during the turn
                // (`pi.sendUserMessage` may start the next one).
                server.apply_side_effects().await?;
                if server.shared.write_failed() {
                    return Err(RpcServerError::Disconnected);
                }
                continue;
            }
            // Work handed back by a prompt preflight or an extension
            // command running off the main loop.
            internal = internal_rx.recv() => {
                if let Some(internal) = internal {
                    server.handle_internal(internal).await?;
                }
                if server.shared.write_failed() {
                    return Err(RpcServerError::Disconnected);
                }
                continue;
            }
            line = line_rx.recv() => line,
        };

        // The turn has announced `agent_settled` but not yet freed its slot:
        // let it finish first so a client reacting to the event is not told
        // the agent is busy.
        if line.is_some() && server.current.is_some() && server.shared.settled() {
            let finished = done_rx.recv().await;
            server.handle_done(finished).await?;
            server.apply_side_effects().await?;
        }

        match line {
            Some(line) => server.handle_line(&line).await?,
            // stdin EOF (or a read error) → graceful shutdown.
            None => break,
        }

        // A failed stdout write means the consumer went away; stop even
        // when the failing write belonged to a `prompt` sent as a
        // notification (which owes no response).
        if server.shared.write_failed() {
            return Err(RpcServerError::Disconnected);
        }
    }

    // Let the in-flight turn finish and flush its events.
    server.drain_in_flight(&mut done_rx).await?;
    server.shutdown_extensions().await;

    Ok(RpcOutcome {
        requests: server.requests,
        turns: server.shared.turns(),
    })
}

/// Read stdin lines on a task of their own and hand them to the main loop.
///
/// `extension_ui_response` lines are routed to the UI port right here (they
/// are still forwarded, so the main loop can count them and answer a
/// JSON-RPC request id). At EOF every open dialog resolves with its default:
/// nobody is left to answer it, and a turn waiting on one must still drain.
fn spawn_stdin_reader(
    mut lines: tokio::io::Lines<BufReader<tokio::io::Stdin>>,
    eof: bool,
    ui: Option<Arc<RpcExtensionUi>>,
) -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        if !eof {
            loop {
                match lines.next_line().await {
                    Ok(Some(line)) => {
                        if let Some(ui) = ui.as_ref() {
                            if let Some(response) = extension_ui_response(&line) {
                                ui.resolve(&response);
                            }
                        }
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        eprintln!("pi: rpc: stdin read error: {err}");
                        break;
                    }
                }
            }
        }
        if let Some(ui) = ui.as_ref() {
            ui.cancel_dialogs();
        }
    });
    rx
}

/// The response object of an `extension_ui_response` line, in either
/// dialect: upstream's bare `{type:"extension_ui_response", id, …}` or a
/// JSON-RPC call to the method of that name carrying the same fields as
/// `params`.
fn extension_ui_response(line: &str) -> Option<Value> {
    // Cheap pre-filter: the hot path is ordinary commands.
    if !line.contains("extension_ui_response") {
        return None;
    }
    let value: Value = serde_json::from_str(line.trim()).ok()?;
    if value.get("type").and_then(Value::as_str) == Some("extension_ui_response") {
        return Some(value);
    }
    if value.get("method").and_then(Value::as_str) == Some("extension_ui_response") {
        return value.get("params").cloned();
    }
    None
}

// ---------------------------------------------------------------------------
// Server
// ---------------------------------------------------------------------------

// `QueueMode` is the shared `pi_agent_core` type rather than a second copy of
// the same two-value enum. Re-exported here because this module is where the
// `steeringMode` / `followUpMode` verbs live.
pub use pi_agent_core::QueueMode;

/// The thinking levels, in cycling order (upstream's
/// `getAvailableThinkingLevels`).
const THINKING_LEVELS: [ThinkingLevel; 4] = [
    ThinkingLevel::Off,
    ThinkingLevel::Low,
    ThinkingLevel::Medium,
    ThinkingLevel::High,
];

/// [`THINKING_LEVELS`] as the wire labels upstream spells them with.
const THINKING_LEVEL_LABELS: [&str; 4] = ["off", "low", "medium", "high"];

/// Upstream `SourceInfo` for a file-backed resource found by one of the
/// three loaders (user dir, project dir, explicit CLI path).
fn file_source_info(path: &Path, scope: &str, base_dir: Option<&Path>) -> Value {
    let mut info = json!({
        "path": path.to_string_lossy(),
        "source": "local",
        "scope": scope,
        "origin": "top-level",
    });
    if let Some(base_dir) = base_dir {
        info["baseDir"] = json!(base_dir.to_string_lossy());
    }
    info
}

/// The `get_commands` payload (`rpc-mode.ts` `get_commands`): extension
/// commands, then prompt templates, then `skill:<name>` entries, each as
/// `{name, description?, source, sourceInfo}`.
fn slash_command_catalog(
    extensions: &ExtensionRuntime,
    templates: &[PromptTemplate],
    skills: &[Skill],
) -> Vec<Value> {
    use crate::prompt_templates::PromptTemplateSource;
    use crate::skills::SkillSource;
    let mut commands = Vec::new();
    for command in extensions.command_infos() {
        let mut entry = json!({
            "name": command.name,
            "source": "extension",
            "sourceInfo": command.source_info,
        });
        if let Some(description) = command.description {
            entry["description"] = json!(description);
        }
        commands.push(entry);
    }
    for template in templates {
        let scope = match template.source {
            PromptTemplateSource::User => "user",
            PromptTemplateSource::Project => "project",
            PromptTemplateSource::Path => "temporary",
        };
        let mut entry = json!({
            "name": template.name,
            "source": "prompt",
            "sourceInfo": file_source_info(&template.file_path, scope, template.file_path.parent()),
        });
        if !template.description.is_empty() {
            entry["description"] = json!(template.description);
        }
        commands.push(entry);
    }
    for skill in skills {
        let scope = match skill.source {
            SkillSource::User => "user",
            SkillSource::Project => "project",
            SkillSource::Path => "temporary",
        };
        let mut entry = json!({
            "name": format!("skill:{}", skill.name),
            "source": "skill",
            "sourceInfo": file_source_info(&skill.file_path, scope, Some(&skill.base_dir)),
        });
        if !skill.description.is_empty() {
            entry["description"] = json!(skill.description);
        }
        commands.push(entry);
    }
    commands
}

/// Split `/name args` into the command name and its raw arguments
/// (upstream `_tryExecuteExtensionCommand`).
fn slash_invocation(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix('/')?;
    Some(match rest.find(' ') {
        Some(index) => (&rest[..index], &rest[index + 1..]),
        None => (rest, ""),
    })
}

/// Run one extension command (upstream `_tryExecuteExtensionCommand`). A
/// handler failure is reported as an `extension_error` with
/// `extensionPath: "command:<name>"` and `event: "command"`, like upstream.
async fn run_extension_command(extensions: &ExtensionRuntime, name: &str, args: &str) {
    let failure = match extensions.execute_command(name, args).await {
        Ok(outcome) if outcome.is_error => Some(
            outcome
                .error
                .unwrap_or_else(|| "extension command failed".to_string()),
        ),
        Ok(_) => None,
        Err(err) => Some(err.to_string()),
    };
    if let Some(error) = failure {
        extensions.report_error(&format!("command:{name}"), "command", &error);
    }
}

/// Expand `/skill:<name> [args]` into the skill block upstream sends
/// (`agent-session.ts` `_expandSkillCommand`). Unknown skills pass through;
/// an unreadable skill file is reported as an `extension_error` and the text
/// passes through unchanged.
fn expand_skill_command(text: &str, skills: &[Skill], extensions: &ExtensionRuntime) -> String {
    let Some(rest) = text.strip_prefix("/skill:") else {
        return text.to_string();
    };
    let (name, args) = match rest.find(' ') {
        Some(index) => (&rest[..index], rest[index + 1..].trim()),
        None => (rest, ""),
    };
    let Some(skill) = skills.iter().find(|skill| skill.name == name) else {
        return text.to_string();
    };
    match std::fs::read_to_string(&skill.file_path) {
        Ok(content) => {
            let body = crate::frontmatter::strip_frontmatter(&content);
            let block = format!(
                "<skill name=\"{}\" location=\"{}\">\nReferences are relative to {}.\n\n{}\n</skill>",
                skill.name,
                skill.file_path.display(),
                skill.base_dir.display(),
                body.trim(),
            );
            if args.is_empty() {
                block
            } else {
                format!("{block}\n\n{args}")
            }
        }
        Err(err) => {
            extensions.report_error(
                &skill.file_path.to_string_lossy(),
                "skill_expansion",
                &err.to_string(),
            );
            text.to_string()
        }
    }
}

/// Message the spawned turn task sends back when it finishes.
#[derive(Debug)]
struct TurnFinished {
    /// Turn generation — lets the loop discard completions from a turn it
    /// already abandoned via `abort`.
    generation: u64,
    /// 1-based turn number after this turn completed.
    turn: u32,
    /// Last stop reason observed on the event stream.
    stop_reason: StopReason,
    /// Set when the agent loop returned an error.
    error: Option<String>,
}

/// Handle to the single in-flight turn.
struct TurnTask {
    generation: u64,
    /// Request id to answer with once the turn completes. `None` for a
    /// `prompt` sent as a notification.
    request_id: Option<Value>,
    /// Turn-level cancellation flag (checked by the event pump).
    cancel: Arc<AtomicBool>,
    /// Abort handle for the owning task.
    abort: AbortHandle,
}

/// State shared between the server loop and the spawned turn task.
struct SharedState {
    /// Mirror of the conversation log. Kept here (not read through the
    /// agent mutex) so `getState` answers even while a turn holds the
    /// lock.
    messages: parking_lot::Mutex<Vec<Message>>,
    /// Active model. `setModel` writes here; the next turn applies it to
    /// the agent, so a model switch never blocks on an in-flight turn.
    model: parking_lot::Mutex<Model>,
    /// Effective thinking level. Mirrored for the same reason as `model`:
    /// upstream's `RpcSessionState.thinkingLevel` is a plain field, and a
    /// `getState` during a turn must not wait on the agent mutex.
    thinking_level: parking_lot::Mutex<ThinkingLevel>,
    /// `set_steering_mode` / `set_follow_up_mode`. The Rust agent core
    /// runs one turn at a time and has no steering queue, so these are
    /// recorded and reported back in `get_state` rather than dropped —
    /// a client can see what it asked for instead of silently getting
    /// nothing.
    steering_mode: parking_lot::Mutex<QueueMode>,
    follow_up_mode: parking_lot::Mutex<QueueMode>,
    /// `set_auto_compaction`. Reported back in `get_state` and consulted at
    /// every turn boundary by `maybe_auto_compact`, which is what makes the
    /// verb do something.
    auto_compaction: parking_lot::Mutex<bool>,
    /// Thresholds for that check, from `compaction` in `settings.json`
    /// (`config::load_compaction_settings`). Manual `compact` honours the
    /// token numbers but ignores `enabled`, exactly as the interactive
    /// driver does.
    compaction_settings: parking_lot::Mutex<CompactionSettings>,
    retry_policy: parking_lot::Mutex<AgentRetryPolicy>,
    /// Cancels a retry that is sitting out its backoff, without ending the
    /// turn. `abort_retry` acts through this.
    retry_control: Arc<RetryControl>,
    /// Summed token usage over every completed turn.
    usage: parking_lot::Mutex<pi_protocol::Usage>,
    /// Name set by `set_session_name` (upstream `session.sessionName`).
    /// `None` until a client names the session, and read back by
    /// `get_state`.
    session_name: parking_lot::Mutex<Option<String>>,
    /// `bash` messages recorded by the RPC `bash` command
    /// (upstream `recordBashResult`). They are part of the message log
    /// `get_messages` / `get_session_stats` report, so they are kept in
    /// the same order the client issued them.
    bash_messages: parking_lot::Mutex<Vec<pi_protocol::BashExecutionMessage>>,
    /// Runs finished while a turn was streaming. Held back so they cannot
    /// split a tool call from its result, and recorded when the turn ends
    /// (upstream `_pendingBashMessages`).
    pending_bash: parking_lot::Mutex<Vec<pi_protocol::BashExecutionMessage>>,
    /// Set while a `bash` command is executing, cleared when it returns.
    /// `abort_bash` flips it and the executor checks it after the child
    /// exits.
    bash_running: AtomicBool,
    /// Set by `abort_bash` to cancel the child of an in-flight `bash`.
    bash_cancel: Arc<AtomicBool>,
    /// The file the current session's entries are appended to, when one
    /// is open. `None` for `--no-session` and for in-memory runs.
    transcript: parking_lot::Mutex<Option<Transcript>>,
    /// The `(provider, model id)` last written to the open transcript as a
    /// `model_change` (or found in it when it was attached), so an unchanged
    /// selection is not written twice.
    recorded_model: parking_lot::Mutex<Option<(String, String)>>,
    /// The thinking level last written (or found), likewise.
    recorded_thinking: parking_lot::Mutex<Option<String>>,
    /// Completed turn counter.
    turns: AtomicU32,
    /// Set by the turn worker when a stdout write fails, so the main loop
    /// exits even if no response was owed.
    write_failed: AtomicBool,
    /// Set once the turn's `agent_settled` event is on stdout, cleared when
    /// the next turn starts. The turn slot frees a moment later; a command
    /// that arrives in between waits for it (upstream defers a `prompt`
    /// sent while `agent_settled` is being emitted).
    settled: AtomicBool,
}

/// Where a session's entries go on disk.
///
/// JSONL keeps its writer open for the life of the session: re-opening per
/// entry would re-read the whole transcript to recover the parent chain,
/// turning a long session into quadratic I/O. SQLite re-opens per append
/// because its writer owns a connection that must be checkpointed.
enum Transcript {
    Jsonl(session_store::jsonl::JsonlWriter),
    Sqlite(PathBuf),
}

impl Transcript {
    fn open(storage: StorageKind, path: &Path, cwd: &str) -> Result<Self, String> {
        match storage {
            StorageKind::Jsonl => {
                let header = session_store::jsonl::read_lines(path)
                    .map_err(|err| err.to_string())?
                    .0
                    // A file with no header is one this port did not
                    // write; the synthesized header only has to keep the
                    // writer from emitting a second one.
                    .unwrap_or_else(|| {
                        session_store::SessionHeader::new(
                            session_store::new_session_id(),
                            std::path::Path::new(cwd),
                        )
                    });
                session_store::jsonl::JsonlWriter::create(path, &header)
                    .map(Transcript::Jsonl)
                    .map_err(|err| err.to_string())
            }
            StorageKind::Sqlite => Ok(Transcript::Sqlite(path.to_path_buf())),
        }
    }
}

impl SharedState {
    fn new(
        model: Model,
        thinking_level: ThinkingLevel,
        retry_policy: AgentRetryPolicy,
        retry_control: Arc<RetryControl>,
        compaction_settings: CompactionSettings,
        steering_mode: QueueMode,
        follow_up_mode: QueueMode,
    ) -> Self {
        Self {
            messages: parking_lot::Mutex::new(Vec::new()),
            model: parking_lot::Mutex::new(model),
            thinking_level: parking_lot::Mutex::new(thinking_level),
            // Upstream's default for both queues is `one-at-a-time`
            // (`agent.ts:231-232`), and `settings.json` can override it.
            steering_mode: parking_lot::Mutex::new(steering_mode),
            follow_up_mode: parking_lot::Mutex::new(follow_up_mode),
            auto_compaction: parking_lot::Mutex::new(compaction_settings.enabled),
            compaction_settings: parking_lot::Mutex::new(compaction_settings),
            retry_policy: parking_lot::Mutex::new(retry_policy),
            retry_control,
            usage: parking_lot::Mutex::new(pi_protocol::Usage::default()),
            session_name: parking_lot::Mutex::new(None),
            bash_messages: parking_lot::Mutex::new(Vec::new()),
            pending_bash: parking_lot::Mutex::new(Vec::new()),
            transcript: parking_lot::Mutex::new(None),
            recorded_model: parking_lot::Mutex::new(None),
            recorded_thinking: parking_lot::Mutex::new(None),
            bash_running: AtomicBool::new(false),
            bash_cancel: Arc::new(AtomicBool::new(false)),
            turns: AtomicU32::new(0),
            write_failed: AtomicBool::new(false),
            settled: AtomicBool::new(false),
        }
    }

    fn steering_mode(&self) -> QueueMode {
        *self.steering_mode.lock()
    }

    fn set_steering_mode(&self, mode: QueueMode) {
        *self.steering_mode.lock() = mode;
    }

    fn follow_up_mode(&self) -> QueueMode {
        *self.follow_up_mode.lock()
    }

    fn set_follow_up_mode(&self, mode: QueueMode) {
        *self.follow_up_mode.lock() = mode;
    }

    fn auto_compaction(&self) -> bool {
        *self.auto_compaction.lock()
    }

    fn set_auto_compaction(&self, enabled: bool) {
        *self.auto_compaction.lock() = enabled;
        self.compaction_settings.lock().enabled = enabled;
    }

    fn compaction_settings(&self) -> CompactionSettings {
        *self.compaction_settings.lock()
    }

    fn auto_retry(&self) -> bool {
        self.retry_policy.lock().enabled
    }

    fn abort_retry(&self) -> bool {
        self.retry_control.abort()
    }

    fn retry_policy(&self) -> AgentRetryPolicy {
        *self.retry_policy.lock()
    }

    fn set_retry_policy(&self, policy: AgentRetryPolicy) {
        *self.retry_policy.lock() = policy;
    }

    fn model(&self) -> Model {
        self.model.lock().clone()
    }

    fn set_model(&self, model: Model) {
        *self.model.lock() = model;
        self.record_selection();
    }

    fn thinking_level(&self) -> ThinkingLevel {
        *self.thinking_level.lock()
    }

    // Half of the `thinking_level` pair: the server reads the level, and a
    // future RPC verb writes it. Kept so the state surface stays symmetric.
    #[allow(dead_code)]
    fn set_thinking_level(&self, level: ThinkingLevel) {
        *self.thinking_level.lock() = level;
        self.record_selection();
    }

    /// Write the active model / thinking level to the open transcript as
    /// `model_change` / `thinking_level_change`, unless it already holds
    /// them. The one place RPC records a selection: `set_model`,
    /// `cycle_model`, `set_thinking_level`, `cycle_thinking_level` and a
    /// newly attached transcript all end here.
    fn record_selection(&self) {
        let model = self.model();
        let level = self.thinking_level();
        let mut entries = Vec::new();
        {
            let mut guard = self.transcript.lock();
            let Some(sink) = guard.as_mut() else {
                return;
            };
            if let Transcript::Jsonl(writer) = sink {
                writer.set_provider_hint(
                    Some(model.provider.0.clone()),
                    Some(model.api.api_id().to_string()),
                );
            }
            let key = (model.provider.0.clone(), model.id.clone());
            let mut recorded = self.recorded_model.lock();
            if recorded.as_ref() != Some(&key) {
                entries.push(session_store::model_change_entry(&key.0, &key.1));
                *recorded = Some(key);
            }
            let mut recorded = self.recorded_thinking.lock();
            if recorded.as_deref() != Some(level.as_str()) {
                entries.push(session_store::thinking_level_change_entry(level.as_str()));
                *recorded = Some(level.as_str().to_string());
            }
        }
        for entry in entries {
            self.append_entry(entry);
        }
    }

    /// Set the model / level from a resumed session without recording them:
    /// the transcript still attached is the one being left.
    fn restore_selection(&self, model: Option<Model>, level: Option<ThinkingLevel>) {
        if let Some(model) = model {
            *self.model.lock() = model;
        }
        if let Some(level) = level {
            *self.thinking_level.lock() = level;
        }
    }

    fn messages(&self) -> Vec<Message> {
        self.messages.lock().clone()
    }

    /// Record one message in both places a session lives: the in-memory
    /// log the RPC verbs read, and the file upstream would have written.
    ///
    /// Taking the entry alongside the message is deliberate — the
    /// assistant entry carries `usage` and `stopReason`, which the
    /// in-memory `Message` has no room for, so deriving the entry from
    /// the message would silently drop both.
    /// Add to the in-memory log *without* writing to the transcript.
    ///
    /// Only for replaying an existing file's history into memory: those
    /// entries are already durable, and appending them again would
    /// duplicate every message of the resumed session.
    fn push_message(&self, message: Message) {
        self.messages.lock().push(message);
    }

    fn record(&self, message: Message, entry: pi_protocol::SessionEntry) {
        self.messages.lock().push(message);
        self.append_entry(entry);
    }

    /// Append one entry to the open transcript.
    ///
    /// A write failure is reported on stderr rather than propagated: the
    /// turn itself succeeded, the client is already reading its result,
    /// and failing the turn would turn a lost line into a lost answer.
    fn append_entry(&self, entry: pi_protocol::SessionEntry) {
        let mut guard = self.transcript.lock();
        let Some(sink) = guard.as_mut() else {
            return;
        };
        let written = match sink {
            Transcript::Jsonl(writer) => writer
                .append(&entry)
                .map(|_| ())
                .map_err(|err| err.to_string()),
            Transcript::Sqlite(path) => {
                session_store::sqlite::append(path, &entry).map_err(|err| err.to_string())
            }
        };
        if let Err(err) = written {
            eprintln!("pi: rpc: session write failed: {err}");
        }
    }

    /// Attach `sink`. `saved` is what the file already records (a resumed
    /// session) or `None` for a new one; whatever the active selection adds
    /// to it is written now, so a new session starts with its model and
    /// thinking level on record (upstream `createAgentSession`).
    fn set_transcript(
        &self,
        sink: Option<Transcript>,
        saved: Option<&session_store::jsonl::SessionSettings>,
    ) {
        *self.transcript.lock() = sink;
        *self.recorded_model.lock() = saved.and_then(|saved| saved.model.clone());
        *self.recorded_thinking.lock() = saved.and_then(|saved| saved.thinking_level.clone());
        self.record_selection();
    }

    /// Drop every message and record a fresh session (upstream
    /// `newSession`). Returns nothing: the caller mints the new id.
    fn reset_messages(&self) {
        self.messages.lock().clear();
        self.bash_messages.lock().clear();
        self.pending_bash.lock().clear();
        *self.usage.lock() = pi_protocol::Usage::default();
        *self.session_name.lock() = None;
    }

    fn session_name(&self) -> Option<String> {
        self.session_name.lock().clone()
    }

    fn set_session_name(&self, name: String) {
        *self.session_name.lock() = Some(name);
    }

    /// Accumulated token usage across completed turns (upstream sums the
    /// per-message `usage` for `get_session_stats`).
    fn add_usage(&self, usage: pi_protocol::Usage) {
        let mut total = self.usage.lock();
        total.input = total.input.saturating_add(usage.input);
        total.output = total.output.saturating_add(usage.output);
        total.cache_read = total.cache_read.saturating_add(usage.cache_read);
        total.cache_write = total.cache_write.saturating_add(usage.cache_write);
        total.total = total.total.saturating_add(usage.total);
        total.cost.accumulate(&usage.cost);
    }

    fn usage(&self) -> pi_protocol::Usage {
        *self.usage.lock()
    }

    fn bash_messages(&self) -> Vec<pi_protocol::BashExecutionMessage> {
        self.bash_messages.lock().clone()
    }

    /// Record a finished `bash` run: into the message log the next turn is
    /// built from (unless `!!`), and into the session file as a
    /// `bashExecution` message. Returns `true` when the log changed, so the
    /// caller knows the agent's history needs re-syncing.
    fn commit_bash_message(&self, bash: pi_protocol::BashExecutionMessage) -> bool {
        let context = bash.context_message();
        let changed = context.is_some();
        if let Some(message) = context {
            self.messages.lock().push(message);
        }
        self.append_entry(bash.to_entry());
        self.bash_messages.lock().push(bash);
        changed
    }

    fn turns(&self) -> u32 {
        self.turns.load(Ordering::SeqCst)
    }

    /// Record that stdout is no longer usable.
    fn mark_write_failed(&self) {
        self.write_failed.store(true, Ordering::SeqCst);
    }

    fn set_settled(&self, settled: bool) {
        self.settled.store(settled, Ordering::SeqCst);
    }

    fn settled(&self) -> bool {
        self.settled.load(Ordering::SeqCst)
    }

    /// Whether a stdout write has failed since startup.
    fn write_failed(&self) -> bool {
        self.write_failed.load(Ordering::SeqCst)
    }

    /// Increment the completed-turn counter and return the new value.
    fn bump_turn(&self) -> u32 {
        self.turns.fetch_add(1, Ordering::SeqCst) + 1
    }
}

/// Serialized stdout sink. Cloned into the turn task so events stream
/// while the main loop keeps reading stdin.
///
/// The [`Dialect`] is fixed from the first stdin line and carried here so
/// the turn task — which runs detached from the read loop — emits the same
/// framing the rest of the session uses.
#[derive(Clone)]
struct Writer {
    out: Arc<AsyncMutex<Stdout>>,
    dialect: Dialect,
}

impl Writer {
    fn new(dialect: Dialect) -> Self {
        Self {
            out: Arc::new(AsyncMutex::new(tokio::io::stdout())),
            dialect,
        }
    }

    async fn write_value(&self, value: &Value) -> Result<(), RpcServerError> {
        let mut line = value.to_string();
        line.push('\n');
        let mut guard = self.out.lock().await;
        guard
            .write_all(line.as_bytes())
            .await
            .map_err(RpcServerError::from_stdout)?;
        guard.flush().await.map_err(RpcServerError::from_stdout)?;
        Ok(())
    }

    async fn write_response(&self, response: &Response) -> Result<(), RpcServerError> {
        let value = serde_json::to_value(response).map_err(|err| {
            RpcServerError::Io(std::io::Error::other(format!(
                "failed to serialize JSON-RPC response: {err}"
            )))
        })?;
        self.write_value(&value).await
    }

    async fn write_notification(&self, method: &str, params: Value) -> Result<(), RpcServerError> {
        if self.dialect == Dialect::Upstream {
            // Upstream emits agent events bare; the `method` wrapper only
            // exists in the JSON-RPC framing.
            let _ = method;
            return self.write_value(&self.dialect.event(params)).await;
        }
        self.write_value(&json!({
            "jsonrpc": JSONRPC_VERSION,
            "method": method,
            "params": params,
        }))
        .await
    }
}

/// Who is owed an answer for one `prompt`.
#[derive(Debug, Clone)]
enum PromptReply {
    /// Nobody: a JSON-RPC notification, or a message an extension sent.
    None,
    /// An upstream-envelope `prompt`, answered with `{disposition}` as soon
    /// as the prompt is handled, queued or started.
    Upstream(Option<Value>),
    /// A JSON-RPC `prompt` request, answered when its turn completes.
    JsonRpc(Value),
}

/// Work a task running off the main loop hands back to it.
#[derive(Debug)]
enum Internal {
    /// A prompt finished its preflight (`input` handlers, skill / template
    /// expansion) and should start a turn now.
    Start { reply: PromptReply, text: String },
    /// An extension command finished: apply what extensions recorded
    /// (`pi.sendUserMessage`, `pi.appendEntry`, `pi.setSessionName`).
    SideEffects,
}

/// Everything a prompt preflight needs, cloned out of the server so it can
/// run on its own task while the main loop keeps reading stdin.
#[derive(Clone)]
struct PromptContext {
    extensions: Arc<ExtensionRuntime>,
    prompt_templates: Arc<Vec<PromptTemplate>>,
    skills: Arc<Vec<Skill>>,
    queues: AgentQueues,
    writer: Writer,
    internal_tx: mpsc::UnboundedSender<Internal>,
}

impl PromptContext {
    /// Skill expansion, then prompt templates (upstream order).
    fn expand(&self, text: &str) -> String {
        let expanded = expand_skill_command(text, &self.skills, &self.extensions);
        expand_prompt_template(&expanded, &self.prompt_templates)
    }

    /// Run the `input` chain. `None` means a handler claimed the input.
    async fn run_input_handlers(
        &self,
        text: &str,
        streaming_behavior: Option<ExtensionStreamingBehavior>,
    ) -> Option<String> {
        if !self.extensions.has_subscriber_for("input") {
            return Some(text.to_string());
        }
        match crate::extensions::input_event::dispatch_from(
            &self.extensions,
            text,
            Vec::new(),
            streaming_behavior,
            InputSource::Rpc,
        )
        .await
        {
            InputEventOutcome::Continue { text, .. } => Some(text),
            InputEventOutcome::Block { .. } => None,
        }
    }

    /// Push one user message onto the agent's live queues.
    fn enqueue(&self, behavior: ExtensionStreamingBehavior, text: String) {
        let message = Message {
            role: Role::User,
            content: vec![Content::text(text)],
            model: None,
        };
        match behavior {
            ExtensionStreamingBehavior::Steer => self.queues.steer(message),
            ExtensionStreamingBehavior::FollowUp => self.queues.follow_up(message),
        }
    }

    async fn reply(&self, reply: &PromptReply, command: &str, result: Result<Value, String>) {
        let line = match reply {
            PromptReply::None => return,
            PromptReply::Upstream(id) => {
                self.writer
                    .dialect
                    .reply(id.as_ref(), command, result.map(Some))
            }
            PromptReply::JsonRpc(id) => match result {
                Ok(data) => match serde_json::to_value(Response::success(Some(id.clone()), data)) {
                    Ok(value) => value,
                    Err(_) => return,
                },
                Err(message) => match serde_json::to_value(Response::error(
                    Some(id.clone()),
                    JsonRpcError::internal(message),
                )) {
                    Ok(value) => value,
                    Err(_) => return,
                },
            },
        };
        let _ = self.writer.write_value(&line).await;
    }
}

/// Parse upstream's `streamingBehavior` field.
fn streaming_behavior(raw: Option<&str>) -> Result<Option<ExtensionStreamingBehavior>, String> {
    match raw {
        None => Ok(None),
        Some("steer") => Ok(Some(ExtensionStreamingBehavior::Steer)),
        Some("followUp") | Some("follow_up") => Ok(Some(ExtensionStreamingBehavior::FollowUp)),
        Some(other) => Err(format!(
            "streamingBehavior must be \"steer\" or \"followUp\", got {other:?}"
        )),
    }
}

struct Server {
    agent: Arc<AsyncMutex<Agent>>,
    /// Shared handle to the agent's steering / follow-up queues. Cloned out
    /// before any run, so `steer` / `follow_up` reach a run in flight and
    /// land at its next turn boundary (upstream `Agent.steer` / `followUp`).
    queues: AgentQueues,
    writer: Writer,
    shared: Arc<SharedState>,
    models: Arc<Models>,
    /// Credential check for restoring a resumed session's model.
    router: Option<crate::provider::ProviderRouter>,
    session_id: String,
    /// File the current transcript is appended to, when the caller named a
    /// session directory. `None` for an in-memory session.
    session_path: Option<PathBuf>,
    /// Root `new_session` / `switch_session` create or read files under.
    session_dir: Option<PathBuf>,
    /// Backend for the two verbs above.
    storage: StorageKind,
    /// Recorded in a fresh session header and in an exported document.
    cwd: String,
    /// Compaction reuses the same streaming implementation as the agent,
    /// so the summarizer call goes through the same adapter.
    stream_fn: SharedStreamFn,
    /// Tool definitions, for `export_html`'s `tools` field.
    tool_definitions: Vec<pi_protocol::ToolDefinition>,
    /// System prompt, for `export_html`'s `systemPrompt` field.
    export_system_prompt: Option<String>,
    prompt_templates: Arc<Vec<PromptTemplate>>,
    skills: Arc<Vec<Skill>>,
    /// The loaded extensions (empty when none).
    extensions: Arc<ExtensionRuntime>,
    /// The extension UI port, when extensions were loaded with one.
    extension_ui: Option<Arc<RpcExtensionUi>>,
    /// Session metadata the built-in tools read; see [`Self::sync_environment`].
    session_environment: crate::tool_executor::SessionEnvironmentSlot,
    /// Keeps the `ui_prompt_start` / `ui_prompt_end` observer alive: the UI
    /// port only holds a weak reference to it.
    _prompt_observer: Option<Arc<dyn UiPromptObserver>>,
    internal_tx: mpsc::UnboundedSender<Internal>,
    /// Taken by [`run_inner`] for its select loop.
    internal_rx: Option<mpsc::UnboundedReceiver<Internal>>,
    done_tx: mpsc::UnboundedSender<TurnFinished>,
    generation: u64,
    current: Option<TurnTask>,
    requests: u64,
}

impl Server {
    fn with_dialect(
        options: RpcServerOptions,
        done_tx: mpsc::UnboundedSender<TurnFinished>,
        dialect: Dialect,
    ) -> Self {
        // Read once here rather than leaving the loop on its built-in
        // defaults, so `settings.json`'s `retry.enabled: false` is honoured
        // in RPC mode too.
        let retry_policy = crate::config::load_agent_retry_policy_default();
        let retry_control = Arc::new(RetryControl::new());
        let mut agent = Agent::new(
            AgentOptions::new(
                options.model.clone(),
                options.stream_fn.clone(),
                options.system_prompt.clone(),
            )
            // RPC clients drive the same coding agent the TUI does, so
            // tool calls must execute for real instead of hitting the
            // Stage 2 stub.
            .with_tool_executor(options.tool_executor)
            // …and are gated the same way. Without a render loop there is
            // nobody to ask, so a gated call is refused rather than run.
            .with_before_tool_call(
                crate::tool_permission::PermissionGate::new(options.permission_mode).into_arc(),
            )
            // The agent-level retry budget comes from `settings.retry` and
            // stays changeable: `set_auto_retry` rewrites the policy on the
            // live loop, and the control handle is what `abort_retry`
            // cancels.
            .with_retry_policy(retry_policy)
            .with_retry_control(retry_control.clone()),
        );
        // A caller that passes no level gets the one the binary would have
        // resolved for this model, so `getState` always reports the level the
        // next turn will actually run at rather than a placeholder.
        let supports = crate::thinking::model_supports_thinking(&options.model);
        let requested = options.thinking_level.unwrap_or_else(|| {
            crate::config::thinking_level_for_model_default(
                &options.model.provider.0,
                &options.model.id,
            )
        });
        let thinking_level = crate::thinking::clamp_thinking_level(supports, requested);
        agent.set_thinking_level(thinking_level);
        let session_dir = options.session_dir.clone();
        // Same reason as the retry policy above: `compaction.enabled` in
        // `settings.json` decides whether the automatic check runs at all.
        let compaction_settings = crate::config::load_compaction_settings_default();
        let (steering_mode, follow_up_mode) = crate::config::load_queue_modes_default();
        agent.set_steering_mode(steering_mode);
        agent.set_follow_up_mode(follow_up_mode);

        // The extension runtime, wired the way print mode and the TUI wire
        // it: tool hooks (`tool_call` / `tool_result`), the in-run lifecycle
        // seam (`before_agent_start`, `context`, provider boundary,
        // `agent_settled`), and a fan-out of every agent event
        // (`agent_start`, `turn_*`, `message_*`, `tool_execution_*`).
        let extensions = options.extensions;
        crate::extensions::hook::install_tool_hooks(&mut agent, Some(&extensions));
        crate::nested_tool_calls::set_agent_event_sink(agent.event_sink());
        let mut prompt_observer: Option<Arc<dyn UiPromptObserver>> = None;
        if extensions.host().is_some() {
            let hooks = Arc::new(ExtensionLifecycleHooks::new(extensions.clone()));
            agent.hooks_mut().lifecycle = Some(hooks.clone());
            let observer: Arc<dyn UiPromptObserver> = hooks;
            if let Some(ui) = options.extension_ui.as_ref() {
                ui.set_prompt_observer(Arc::downgrade(&observer));
            }
            prompt_observer = Some(observer);
        }
        if extensions.has_any_subscriber() {
            let events = agent.subscribe();
            crate::agent_session::extension_events::spawn_extension_event_pump(
                extensions.clone(),
                None,
                events,
            );
        }
        let queues = agent.queues();

        let shared = Arc::new(SharedState::new(
            options.model,
            thinking_level,
            retry_policy,
            retry_control,
            compaction_settings,
            steering_mode,
            follow_up_mode,
        ));
        let writer = Writer::new(dialect);
        // Extension UI requests and `extension_ui` errors go out through the
        // same writer as everything else, framed for this dialect.
        if let Some(ui) = options.extension_ui.as_ref() {
            let (tx, rx) = mpsc::unbounded_channel();
            ui.attach(tx);
            tokio::spawn(forward_extension_lines(writer.clone(), rx));
        }
        let (internal_tx, internal_rx) = mpsc::unbounded_channel();
        let mut server = Self {
            agent: Arc::new(AsyncMutex::new(agent)),
            queues,
            writer,
            shared,
            models: Arc::new(options.models),
            router: options.router,
            session_id: options.session_id,
            session_path: None,
            session_dir,
            storage: options.storage,
            cwd: options.cwd,
            stream_fn: options.stream_fn,
            tool_definitions: options.tool_definitions,
            export_system_prompt: options.system_prompt_for_export,
            prompt_templates: Arc::new(options.prompt_templates),
            skills: Arc::new(options.skills),
            extensions,
            extension_ui: options.extension_ui,
            session_environment: options.session_environment,
            _prompt_observer: prompt_observer,
            internal_tx,
            internal_rx: Some(internal_rx),
            done_tx,
            generation: 0,
            current: None,
            requests: 0,
        };
        // Upstream mints the session file when the session is created, not
        // when the first entry is written, so `get_state` can name it from
        // the start. Failing here is not fatal: the RPC surface still
        // works, it just stops recording a transcript.
        if let Err(err) = server.open_fresh_session() {
            eprintln!("pi: rpc: not recording a session: {err}");
        }
        server
    }

    fn prompt_context(&self) -> PromptContext {
        PromptContext {
            extensions: self.extensions.clone(),
            prompt_templates: self.prompt_templates.clone(),
            skills: self.skills.clone(),
            queues: self.queues.clone(),
            writer: self.writer.clone(),
            internal_tx: self.internal_tx.clone(),
        }
    }

    /// Deliver one extension event from the main loop. Best-effort, like
    /// every other caller: a broken handler must not change the verb.
    async fn emit_extension_event(&self, event: ExtensionEvent) {
        self.extensions.deliver_event(&event).await;
    }

    /// Dispatch a `session_before_*` event; `true` when a handler vetoed
    /// with `{ cancel: true }`.
    async fn extension_vetoed(&self, event: ExtensionEvent) -> bool {
        self.extensions
            .dispatch_event(&event)
            .await
            .is_some_and(|outcome| {
                outcome
                    .results
                    .iter()
                    .any(|result| result.get("cancel").and_then(Value::as_bool) == Some(true))
            })
    }

    /// stdin closed: tell the extensions the process is quitting, bounded
    /// so a wedged handler cannot hold the exit, then close the UI port.
    async fn shutdown_extensions(&self) {
        let _ = tokio::time::timeout(
            Duration::from_secs(10),
            self.extensions
                .deliver_shutdown(SessionShutdownReason::Quit),
        )
        .await;
        if let Some(ui) = self.extension_ui.as_ref() {
            ui.close();
        }
    }

    // -- stdin handling ---------------------------------------------------

    /// Publish the session id / file, model and thinking level to the tools'
    /// session slot. Every verb that changes one of them (`set_model`,
    /// `cycle_model`, `set_thinking_level`, `new_session`, `switch_session`,
    /// `fork`, `clone`, …) arrives as a line, so refreshing after each line
    /// covers them all without a call per verb.
    fn sync_environment(&self) {
        let model = self.shared.model();
        crate::session_env::refresh(
            &self.session_environment,
            &self.session_id,
            self.session_path.as_deref(),
            Some(&model.provider.0),
            Some(&model.id),
            Some(self.shared.thinking_level()),
        );
    }

    async fn handle_line(&mut self, line: &str) -> Result<(), RpcServerError> {
        let result = self.dispatch_line(line).await;
        self.sync_environment();
        result
    }

    async fn dispatch_line(&mut self, line: &str) -> Result<(), RpcServerError> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        self.requests += 1;

        let value: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(err) => {
                return self
                    .writer
                    .write_response(&Response::error(
                        None,
                        JsonRpcError::parse_error(err.to_string()),
                    ))
                    .await;
            }
        };

        if self.writer.dialect == Dialect::Upstream {
            return self.handle_upstream_line(&value).await;
        }

        let incoming = match parse_incoming(value.clone()) {
            Ok(incoming) => incoming,
            Err(err) => {
                let id = value
                    .get("id")
                    .filter(|id| matches!(id, Value::String(_) | Value::Number(_) | Value::Null))
                    .cloned();
                return self.writer.write_response(&Response::error(id, err)).await;
            }
        };

        self.handle_incoming(incoming).await
    }

    async fn handle_incoming(&mut self, incoming: Incoming) -> Result<(), RpcServerError> {
        let expects_response = matches!(incoming, Incoming::Request(_));
        let id = incoming.id().cloned();
        let method = incoming.method().to_string();
        let params = incoming.params().cloned();

        match method.as_str() {
            "prompt" => self.handle_prompt(expects_response, id, params).await,
            // Already routed to the waiting dialog by the stdin reader.
            "extension_ui_response" => {
                self.respond(expects_response, Response::success(id, json!({})))
                    .await
            }
            "abort" => self.handle_abort(expects_response, id).await,
            "getState" | "get_state" => self.handle_get_state(expects_response, id).await,
            "setModel" | "set_model" => self.handle_set_model(expects_response, id, params).await,
            _ => {
                self.respond(
                    expects_response,
                    Response::error(id, JsonRpcError::method_not_found(&method)),
                )
                .await
            }
        }
    }

    // -- upstream envelope dialect ---------------------------------------

    /// Dispatch one upstream-envelope command.
    async fn handle_upstream_line(&mut self, value: &Value) -> Result<(), RpcServerError> {
        // Already routed to the waiting dialog by the stdin reader; upstream
        // answers nothing for it.
        if value.get("type").and_then(Value::as_str) == Some("extension_ui_response") {
            return Ok(());
        }
        let command = match Command::parse(value) {
            Ok(command) => command,
            Err(message) => {
                // The `command` name is unknown here, so the reply carries
                // an empty one — the shape upstream's union requires
                // (`command: string`).
                return self.upstream_reply(None, "", Err(message)).await;
            }
        };
        let id = command.id_value();
        // These three answer on their own schedule: after the extension
        // command / `input` chain ran, which may be on another task.
        match command.kind.as_str() {
            "prompt" => return self.upstream_prompt(&command).await,
            "steer" | "follow_up" => return self.upstream_queue_input(&command).await,
            _ => {}
        }
        match self.dispatch_upstream(&command).await {
            Ok(data) => self.upstream_reply(id, &command.kind, Ok(data)).await,
            Err(message) => self.upstream_reply(id, &command.kind, Err(message)).await,
        }
    }

    /// Run one upstream command.
    ///
    /// Every branch returns the `data` payload for the response or a
    /// human-readable failure. Commands the port does not implement go
    /// through [`envelope::not_implemented`] rather than a fabricated
    /// success: a client that reads `"success": true` has no way to tell
    /// an unimplemented command from a real one, and would silently lose
    /// the work it asked for.
    async fn dispatch_upstream(&mut self, command: &Command) -> Result<Option<Value>, String> {
        match command.kind.as_str() {
            "abort" => self.upstream_abort().await,
            "get_state" => self.upstream_state().await,
            "set_model" | "cycle_model" => {
                let previous = self.shared.model().id;
                let result = if command.kind == "set_model" {
                    self.upstream_set_model(command).await
                } else {
                    self.upstream_cycle_model().await
                };
                let current = self.shared.model().id;
                if result.is_ok() && current != previous {
                    self.emit_extension_event(ExtensionEvent::ModelSelect {
                        model: current,
                        previous_model: Some(previous),
                        source: if command.kind == "set_model" {
                            pi_protocol::ModelSelectSource::Set
                        } else {
                            pi_protocol::ModelSelectSource::Cycle
                        },
                    })
                    .await;
                }
                result
            }
            "get_available_models" => self.upstream_available_models().await,
            "set_thinking_level" | "cycle_thinking_level" => {
                let previous = self.shared.thinking_level();
                let result = if command.kind == "set_thinking_level" {
                    self.upstream_set_thinking_level(command).await
                } else {
                    self.upstream_cycle_thinking_level(command).await
                };
                let current = self.shared.thinking_level();
                if result.is_ok() && current != previous {
                    self.emit_extension_event(ExtensionEvent::ThinkingLevelSelect {
                        level: crate::thinking::level_label(current).to_string(),
                        previous_level: crate::thinking::level_label(previous).to_string(),
                    })
                    .await;
                }
                result
            }
            "get_available_thinking_levels" => Ok(Some(json!({ "levels": THINKING_LEVEL_LABELS }))),
            "set_steering_mode" => self.upstream_set_queue_mode(command, true).await,
            "set_follow_up_mode" => self.upstream_set_queue_mode(command, false).await,
            "set_auto_compaction" => {
                let enabled = command.bool_field("enabled")?;
                self.shared.set_auto_compaction(enabled);
                // Upstream `setAutoCompactionEnabled` writes
                // `compaction.enabled` through the settings manager
                // (`agent-session.ts:2459`), so the toggle survives a restart.
                let sources = crate::config::ConfigSources::discover(Path::new(&self.cwd));
                if let Err(err) = crate::config::save_user_setting(
                    &sources,
                    "compaction.enabled",
                    Value::Bool(enabled),
                ) {
                    tracing::warn!(
                        %err,
                        "set_auto_compaction applied in memory but could not be written to settings.json"
                    );
                }
                Ok(None)
            }
            "set_auto_retry" => self.upstream_set_auto_retry(command).await,
            "get_last_assistant_text" => self.upstream_last_assistant_text().await,
            "get_messages" => Ok(Some(json!({ "messages": self.wire_messages() }))),
            "get_commands" => Ok(Some(json!({
                "commands": slash_command_catalog(
                    &self.extensions,
                    &self.prompt_templates,
                    &self.skills,
                ),
            }))),

            // Prompting
            "clear_queue" => self.upstream_clear_queue().await,
            "new_session" => self.upstream_new_session().await,

            // Compaction
            "compact" => self.upstream_compact(command).await,

            // Retry
            "abort_retry" => self.upstream_abort_retry(),

            // Bash
            "bash" => self.upstream_bash(command).await,
            "abort_bash" => self.upstream_abort_bash(),

            // Session
            "get_session_stats" => Ok(Some(self.session_stats())),
            "export_html" => self.upstream_export_html(command),
            "switch_session" => self.upstream_switch_session(command).await,
            "fork" => self.upstream_fork(command).await,
            "clone" => self.upstream_clone().await,
            "get_fork_messages" => Ok(Some(json!({
                "messages": self.fork_messages(),
            }))),
            "get_entries" => self.upstream_get_entries(command),
            "get_tree" => self.upstream_get_tree(command),
            "set_session_name" => {
                let result = self.upstream_set_session_name(command);
                if result.is_ok() {
                    self.emit_extension_event(ExtensionEvent::SessionInfoChanged {
                        name: self.shared.session_name(),
                    })
                    .await;
                }
                result
            }
            other => {
                let known = envelope::COMMANDS
                    .iter()
                    .find(|info| info.name == other)
                    .is_some();
                if known {
                    Err(envelope::not_implemented(other))
                } else {
                    Err(format!("Unknown command: {other}"))
                }
            }
        }
    }

    /// `prompt` (`rpc-mode.ts` `prompt` → `session.prompt`).
    async fn upstream_prompt(&mut self, command: &Command) -> Result<(), RpcServerError> {
        let id = command.id_value();
        let text = match command.string_field("message") {
            Ok(text) => text.to_string(),
            Err(message) => return self.upstream_reply(id, "prompt", Err(message)).await,
        };
        if text.trim().is_empty() {
            return self
                .upstream_reply(
                    id,
                    "prompt",
                    Err("prompt: \"message\" must be non-empty".to_string()),
                )
                .await;
        }
        let behavior = match streaming_behavior(command.optional_string("streamingBehavior")) {
            Ok(behavior) => behavior,
            Err(message) => return self.upstream_reply(id, "prompt", Err(message)).await,
        };
        self.begin_prompt(PromptReply::Upstream(id), text, behavior)
            .await
    }

    /// The shared half of `prompt` for both dialects, in upstream's order
    /// (`agent-session.ts` `prompt`):
    ///
    /// 1. `/name args` naming an extension command runs the command — even
    ///    mid-turn — and nothing reaches the model;
    /// 2. the `input` chain may rewrite or claim the text;
    /// 3. `/skill:<name>` and prompt templates are expanded;
    /// 4. mid-turn, the result is queued per `streamingBehavior`;
    ///    otherwise it starts a turn.
    ///
    /// Steps 1 and 2 run extension code, which may open a dialog whose
    /// answer arrives on stdin, so they run on their own task and hand the
    /// turn start back through [`Internal::Start`].
    async fn begin_prompt(
        &mut self,
        reply: PromptReply,
        text: String,
        behavior: Option<ExtensionStreamingBehavior>,
    ) -> Result<(), RpcServerError> {
        let ctx = self.prompt_context();
        if let Some((name, args)) = slash_invocation(&text) {
            if self.extensions.has_command(name) {
                let name = name.to_string();
                let args = args.to_string();
                tokio::spawn(async move {
                    run_extension_command(&ctx.extensions, &name, &args).await;
                    ctx.reply(&reply, "prompt", Ok(json!({ "disposition": "handled" })))
                        .await;
                    let _ = ctx.internal_tx.send(Internal::SideEffects);
                });
                return Ok(());
            }
        }
        let streaming = self.current.is_some();
        if streaming && behavior.is_none() {
            return self.reply_busy(&reply).await;
        }
        let behavior = if streaming { behavior } else { None };
        if !self.extensions.has_subscriber_for("input") {
            let expanded = ctx.expand(&text);
            return self.deliver_prompt(reply, expanded, behavior).await;
        }
        tokio::spawn(async move {
            let Some(text) = ctx.run_input_handlers(&text, behavior).await else {
                ctx.reply(&reply, "prompt", Ok(json!({ "disposition": "handled" })))
                    .await;
                return;
            };
            let expanded = ctx.expand(&text);
            match behavior {
                Some(behavior) => {
                    ctx.enqueue(behavior, expanded);
                    ctx.reply(&reply, "prompt", Ok(json!({ "disposition": "queued" })))
                        .await;
                }
                None => {
                    let _ = ctx.internal_tx.send(Internal::Start {
                        reply,
                        text: expanded,
                    });
                }
            }
        });
        Ok(())
    }

    /// Queue a preflighted prompt mid-turn, or start a turn with it.
    async fn deliver_prompt(
        &mut self,
        reply: PromptReply,
        text: String,
        behavior: Option<ExtensionStreamingBehavior>,
    ) -> Result<(), RpcServerError> {
        match behavior {
            Some(behavior) => {
                let ctx = self.prompt_context();
                ctx.enqueue(behavior, text);
                ctx.reply(&reply, "prompt", Ok(json!({ "disposition": "queued" })))
                    .await;
                Ok(())
            }
            None => self.start_turn(reply, text).await,
        }
    }

    /// Start a turn for `text` and answer the prompt.
    async fn start_turn(&mut self, reply: PromptReply, text: String) -> Result<(), RpcServerError> {
        if self.current.is_some() {
            // Another prompt won the race through its preflight.
            return self.reply_busy(&reply).await;
        }
        self.generation += 1;
        self.shared.set_settled(false);
        let generation = self.generation;
        let request_id = match &reply {
            PromptReply::JsonRpc(id) => Some(id.clone()),
            _ => None,
        };
        // A JSON-RPC prompt is answered when its turn completes
        // (`handle_done`); upstream answers once the run is prepared, right
        // before the agent loop starts, so the turn task writes that reply.
        let started =
            matches!(reply, PromptReply::Upstream(_)).then(|| (self.prompt_context(), reply));
        self.current = Some(self.spawn_turn(generation, request_id, text, started));
        Ok(())
    }

    async fn reply_busy(&self, reply: &PromptReply) -> Result<(), RpcServerError> {
        match reply {
            PromptReply::None => Ok(()),
            PromptReply::JsonRpc(id) => {
                self.writer
                    .write_response(&Response::error(Some(id.clone()), JsonRpcError::busy()))
                    .await
            }
            PromptReply::Upstream(id) => {
                self.upstream_reply(
                    id.clone(),
                    "prompt",
                    Err("Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message.".to_string()),
                )
                .await
            }
        }
    }

    async fn handle_internal(&mut self, internal: Internal) -> Result<(), RpcServerError> {
        match internal {
            Internal::Start { reply, text } => self.start_turn(reply, text).await,
            Internal::SideEffects => self.apply_side_effects().await,
        }
    }

    /// Apply what extensions recorded since the last drain: entries and
    /// custom messages go to the transcript, a session name is adopted, and
    /// `pi.sendUserMessage` prompts run — queued per `deliverAs` mid-turn,
    /// otherwise as a new turn (upstream `sendUserMessage` → `prompt`).
    async fn apply_side_effects(&mut self) -> Result<(), RpcServerError> {
        if self.extensions.host().is_none() {
            return Ok(());
        }
        let effects = self.extensions.drain_side_effects();
        let extension_entry = |kind: &str, payload: Value| pi_protocol::SessionEntry::Extension {
            extension: "extension".to_string(),
            kind: kind.to_string(),
            payload,
        };
        for entry in effects.entries {
            self.shared
                .append_entry(extension_entry(&entry.custom_type, entry.data));
        }
        for message in effects.messages {
            self.shared
                .append_entry(extension_entry("message", message));
        }
        if let Some(name) = effects.session_name {
            self.shared.set_session_name(name);
        }
        for message in effects.user_messages {
            if self.current.is_some() {
                let behavior = match message.deliver_as {
                    Some(pi_extensions::ExtensionDeliverAs::Steer) => {
                        ExtensionStreamingBehavior::Steer
                    }
                    _ => ExtensionStreamingBehavior::FollowUp,
                };
                self.prompt_context().enqueue(behavior, message.text);
            } else {
                self.start_turn(PromptReply::None, message.text).await?;
            }
        }
        Ok(())
    }

    async fn upstream_abort(&mut self) -> Result<Option<Value>, String> {
        match self.current.take() {
            Some(task) => {
                task.cancel.store(true, Ordering::SeqCst);
                task.abort.abort();
                self.extensions.set_agent_busy(false);
                self.flush_pending_bash().await;
                let turn = self.shared.bump_turn();
                self.writer
                    .write_notification(
                        "event",
                        json!({
                            "type": "turn_end",
                            "turn": turn,
                            "usage": Usage::default(),
                            "stop_reason": StopReason::Aborted,
                            "tool_results": 0,
                        }),
                    )
                    .await
                    .map_err(|err| err.to_string())?;
                Ok(None)
            }
            // Idempotent, like the JSON-RPC path.
            None => Ok(None),
        }
    }

    /// Upstream's `RpcSessionState` (`rpc-types.ts:96-108`).
    ///
    /// Deliberately a different object from the JSON-RPC `get_state`
    /// result: the two protocols disagree about what "state" means, and a
    /// client written for either must not receive the other's shape.
    async fn upstream_state(&self) -> Result<Option<Value>, String> {
        Ok(Some(json!({
            "model": model_to_wire(&self.shared.model()),
            "thinkingLevel": crate::thinking::level_label(self.shared.thinking_level()),
            "isStreaming": self.current.is_some(),
            // Compaction runs inside the interactive driver; RPC has no
            // trigger of its own, so a turn is never compacting here.
            "isCompacting": false,
            "steeringMode": self.shared.steering_mode().as_str(),
            "followUpMode": self.shared.follow_up_mode().as_str(),
            "sessionId": &self.session_id,
            "sessionFile": self
                .session_path
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            "sessionName": self.shared.session_name(),
            "autoCompactionEnabled": self.shared.auto_compaction(),
            // pi-rust addition: upstream records `set_auto_retry` but has
            // no `RpcSessionState` field for it, so a client that set it
            // had no way to read it back. The agent-level retry policy is
            // fixed at construction, so this reflects the recorded
            // request, not the loop's behaviour.
            "autoRetryEnabled": self.shared.auto_retry(),
            "messageCount": self.shared.messages().len(),
            // `steer` / `follow_up` messages not yet delivered to the model.
            "pendingMessageCount": self.queues.steering_len() + self.queues.follow_up_len(),
        })))
    }

    async fn upstream_set_model(&mut self, command: &Command) -> Result<Option<Value>, String> {
        let model = self.resolve_command_model(command).await?;
        self.shared.set_model(model.clone());
        Ok(Some(model_to_wire(&model)))
    }

    /// Resolve `{ provider, modelId }` (upstream's spelling; this port's
    /// JSON-RPC `setModel` also accepts `{ model: "provider/id" }`).
    async fn resolve_command_model(&self, command: &Command) -> Result<Model, String> {
        let provider = command.string_field("provider")?;
        let model_id = command.string_field("modelId")?;
        resolve_model(
            &self.models,
            &SetModelParams {
                model: None,
                provider: Some(provider.to_string()),
                model_id: Some(model_id.to_string()),
            },
        )
        .ok_or_else(|| format!("set_model: unknown model {provider}/{model_id}"))
    }

    async fn upstream_cycle_model(&mut self) -> Result<Option<Value>, String> {
        let current = self.shared.model();
        let candidates: Vec<Model> = self.models.iter().map(|(_, model)| model.clone()).collect();
        let Some(next) = candidates
            .iter()
            .position(|model| model.id == current.id && model.provider == current.provider)
            .and_then(|index| candidates.get((index + 1) % candidates.len().max(1)))
            .cloned()
            .or_else(|| candidates.first().cloned())
        else {
            return Err("cycle_model: the model catalog is empty".to_string());
        };
        self.shared.set_model(next.clone());
        // Upstream answers `{ data: { model } | null }` — `null` when there
        // was nothing to cycle to, which is what an empty catalog means.
        Ok(Some(json!({
            "model": model_to_wire(&next),
            "thinkingLevel": crate::thinking::level_label(self.shared.thinking_level()),
            "isScoped": false,
        })))
    }

    async fn upstream_available_models(&self) -> Result<Option<Value>, String> {
        Ok(Some(json!({
            "models": self.models.iter().map(|(_, model)| model_to_wire(model)).collect::<Vec<_>>()
        })))
    }

    async fn upstream_set_thinking_level(
        &mut self,
        command: &Command,
    ) -> Result<Option<Value>, String> {
        let label = command.string_field("level")?;
        let level = THINKING_LEVELS
            .iter()
            .copied()
            .find(|candidate| crate::thinking::level_label(*candidate) == label)
            .ok_or_else(|| {
                format!(
                    "set_thinking_level: unknown level {label:?}; valid values: {}",
                    THINKING_LEVEL_LABELS.join(", ")
                )
            })?;
        let clamped = crate::thinking::clamp_thinking_level(
            crate::thinking::model_supports_thinking(&self.shared.model()),
            level,
        );
        // Recorded in the shared state so the next turn applies it; the
        // agent itself is updated inside the turn worker, which owns the
        // agent mutex.
        self.shared.set_thinking_level(clamped);
        Ok(None)
    }

    /// Step the thinking level by `delta` (default: `1`).
    ///
    /// Upstream's signature takes no argument, so a client written against
    /// it gets the forward step; `delta` is a pi-rust extension so the
    /// other direction is reachable without a restart. A model that does
    /// not support thinking clamps to `off`, which is reported back rather
    /// than silently accepted.
    async fn upstream_cycle_thinking_level(
        &mut self,
        command: &Command,
    ) -> Result<Option<Value>, String> {
        let offset: i64 = command
            .optional_string("delta")
            .unwrap_or("1")
            .parse()
            .unwrap_or(1);
        let current = self.shared.thinking_level();
        let Some(index) = THINKING_LEVELS.iter().position(|level| *level == current) else {
            return Ok(Some(Value::Null));
        };
        let len = THINKING_LEVELS.len() as i64;
        let next = THINKING_LEVELS[((index as i64 + offset).rem_euclid(len)) as usize];
        let clamped = crate::thinking::clamp_thinking_level(
            crate::thinking::model_supports_thinking(&self.shared.model()),
            next,
        );
        self.shared.set_thinking_level(clamped);
        Ok(Some(
            json!({ "level": crate::thinking::level_label(clamped) }),
        ))
    }

    /// `set_auto_retry` (`rpc-mode.ts:544`).
    ///
    /// Upstream's `setAutoRetryEnabled` writes `retry.enabled` through its
    /// settings manager, so the choice survives the next start. This does
    /// both halves: the running loop picks the policy up on the next turn
    /// (`LoopConfig` is rebuilt per run), and the user's `settings.json`
    /// records it.
    async fn upstream_set_auto_retry(
        &mut self,
        command: &Command,
    ) -> Result<Option<Value>, String> {
        let enabled = command.bool_field("enabled")?;
        let mut policy = self.shared.retry_policy();
        policy.enabled = enabled;
        self.shared.set_retry_policy(policy);
        self.agent.lock().await.set_retry_policy(policy);

        // Best-effort. The switch has already taken effect for this session,
        // and a read-only or unparsable settings file should not turn a
        // command the client can see succeed into a failure.
        let sources = crate::config::ConfigSources::discover(Path::new(&self.cwd));
        if let Err(err) =
            crate::config::save_user_setting(&sources, "retry.enabled", Value::Bool(enabled))
        {
            tracing::warn!(
                %err,
                "set_auto_retry applied in memory but could not be written to settings.json"
            );
        }
        Ok(None)
    }

    /// `abort_retry` (`rpc-mode.ts:554`).
    ///
    /// Upstream is `this._retryAbortController?.abort()`: with no retry
    /// running the optional chain short-circuits and the RPC layer still
    /// answers success. That behaviour is kept, but the reply now says which
    /// of the two happened — "the retry was cancelled" and "there was no
    /// retry to cancel" are different facts for a client watching a turn.
    fn upstream_abort_retry(&mut self) -> Result<Option<Value>, String> {
        Ok(Some(json!({ "aborted": self.shared.abort_retry() })))
    }

    async fn upstream_set_queue_mode(
        &mut self,
        command: &Command,
        steering: bool,
    ) -> Result<Option<Value>, String> {
        let raw = command.string_field("mode")?;
        let mode = QueueMode::parse(raw)
            .ok_or_else(|| format!("mode must be \"all\" or \"one-at-a-time\", got {raw:?}"))?;
        let key = if steering {
            self.shared.set_steering_mode(mode);
            self.queues.set_steering_mode(mode);
            "steeringMode"
        } else {
            self.shared.set_follow_up_mode(mode);
            self.queues.set_follow_up_mode(mode);
            "followUpMode"
        };
        // Upstream's `setSteeringMode` / `setFollowUpMode` both write through
        // the settings manager (`agent-session.ts:1902-1914`), so the choice
        // survives the next start. Best-effort: the mode is already live, and
        // an unwritable settings file should not fail a visible command.
        let sources = crate::config::ConfigSources::discover(Path::new(&self.cwd));
        if let Err(err) = crate::config::save_user_setting(
            &sources,
            key,
            Value::String(mode.as_str().to_string()),
        ) {
            tracing::warn!(
                %err,
                key,
                "queue mode applied in memory but could not be written to settings.json"
            );
        }
        Ok(None)
    }

    async fn upstream_last_assistant_text(&self) -> Result<Option<Value>, String> {
        let text = self
            .shared
            .messages()
            .iter()
            .rev()
            .find(|message| message.role == Role::Assistant)
            .map(|message| {
                message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        Content::Text(text) => Some(text.text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        Ok(Some(json!({ "text": text })))
    }

    /// `steer` / `follow_up` (`rpc-mode.ts` → `session.steer` /
    /// `session.followUp`).
    ///
    /// Extension commands cannot be queued; the `input` chain runs (with
    /// `streamingBehavior` set only while a turn is in flight, upstream
    /// #8718); skills and templates are expanded; the message is pushed onto
    /// the agent's live queues, so a steer lands at the next turn boundary
    /// of the run in flight and a follow-up runs once it would stop. Queued
    /// while idle, both are delivered with the next prompt.
    async fn upstream_queue_input(&mut self, command: &Command) -> Result<(), RpcServerError> {
        let id = command.id_value();
        let kind = command.kind.clone();
        let text = match command.string_field("message") {
            Ok(text) => text.to_string(),
            Err(message) => return self.upstream_reply(id, &kind, Err(message)).await,
        };
        if text.trim().is_empty() {
            return self
                .upstream_reply(
                    id,
                    &kind,
                    Err(format!("{kind}: \"message\" must be non-empty")),
                )
                .await;
        }
        if let Some((name, _)) = slash_invocation(&text) {
            if self.extensions.has_command(name) {
                return self
                    .upstream_reply(
                        id,
                        &kind,
                        Err(format!(
                            "Extension command \"/{name}\" cannot be queued. Use prompt() or execute the command when not streaming."
                        )),
                    )
                    .await;
            }
        }
        let behavior = if kind == "steer" {
            ExtensionStreamingBehavior::Steer
        } else {
            ExtensionStreamingBehavior::FollowUp
        };
        let streaming = self.current.is_some().then_some(behavior);
        let ctx = self.prompt_context();
        if !self.extensions.has_subscriber_for("input") {
            ctx.enqueue(behavior, ctx.expand(&text));
            return self
                .upstream_reply(id, &kind, Ok(Some(json!({ "disposition": "queued" }))))
                .await;
        }
        let reply = PromptReply::Upstream(id);
        tokio::spawn(async move {
            let disposition = match ctx.run_input_handlers(&text, streaming).await {
                Some(text) => {
                    ctx.enqueue(behavior, ctx.expand(&text));
                    "queued"
                }
                None => "handled",
            };
            ctx.reply(&reply, &kind, Ok(json!({ "disposition": disposition })))
                .await;
        });
        Ok(())
    }

    /// `clear_queue` (`rpc-mode.ts`).
    ///
    /// Bumping the turn's epoch is what makes this real. Every message
    /// queued under the old epoch is dropped when the turn would have run
    /// it as the next prompt, whether it is still in the channel or the
    /// loop has already taken it off. Answering
    /// `{"steering": [], "followUp": []}` without that step told the client
    /// the messages were dropped while the turn went on to deliver them.
    ///
    /// A prompt the turn has already started is not affected: it is no
    /// longer queued, it is in flight.
    async fn upstream_clear_queue(&mut self) -> Result<Option<Value>, String> {
        let (steering, follow_up) = self.queues.snapshot();
        self.queues.clear_all();
        let texts = |messages: Vec<Message>| -> Vec<String> {
            messages
                .iter()
                .map(|message| {
                    crate::interactive::session_lifecycle::content_text(&message.content)
                })
                .collect()
        };
        Ok(Some(json!({
            "steering": texts(steering),
            "followUp": texts(follow_up),
        })))
    }

    /// `new_session` (`rpc-mode.ts:437`).
    ///
    /// The in-flight turn has to be abortable for this to be safe, and the
    /// Rust server has exactly one turn slot, so the abort here is
    /// unconditional and the reply is never `cancelled` — the caller's
    /// request is the only input and it always succeeds.
    /// Mint a session file for `self.session_id` and point the transcript
    /// at it. The caller decides whether a failure is fatal.
    fn open_fresh_session(&mut self) -> Result<(), String> {
        let Some(dir) = self.session_dir.clone() else {
            return Ok(());
        };
        // `cwd` is the working directory the session runs in, not the
        // directory the file lands in: upstream derives the session
        // directory from the cwd, and its loader re-derives the directory
        // name from `header.cwd` to find the file, so the two have to
        // agree (`session-manager.ts:480`, `safePath`).
        let header =
            session_store::SessionHeader::new(self.session_id.clone(), Path::new(&self.cwd));
        let path = session_store::start_session(&dir, self.storage, &header)?;
        self.session_path = Some(path.clone());
        self.shared.set_transcript(
            Some(Transcript::open(self.storage, &path, &self.cwd)?),
            None,
        );
        Ok(())
    }

    /// Point the transcript at `path`, creating a writer for a fresh file
    /// or re-opening an existing one. A file that cannot be opened stops
    /// recording rather than failing the verb: the in-memory session is
    /// still correct, and `get_state` still names the file.
    fn attach_transcript(&mut self, path: &Path) {
        // Resume in the model / thinking level the session was left in,
        // before the transcript is attached so the restore is not recorded
        // as a change.
        let saved = session_store::read_session_settings(path).unwrap_or_default();
        self.restore_selection(&saved);
        self.shared.set_transcript(
            Transcript::open(self.storage, path, &self.cwd).ok(),
            Some(&saved),
        );
    }

    /// Apply a resumed session's saved model and thinking level (upstream
    /// `createAgentSession`): the model only when it still exists and has
    /// credentials, otherwise the current one stays and a warning goes to
    /// stderr.
    fn restore_selection(&self, saved: &session_store::jsonl::SessionSettings) {
        let mut model = None;
        if let Some((provider, model_id)) = saved.model.as_ref() {
            let current = self.shared.model();
            if current.provider.0 != *provider || current.id != *model_id {
                let found = self
                    .models
                    .get_model(&pi_protocol::ProviderId::new(provider.as_str()), model_id)
                    .cloned()
                    .filter(|candidate| {
                        self.router
                            .as_ref()
                            .is_none_or(|router| router.require(candidate).is_ok())
                    });
                match found {
                    Some(found) => model = Some(found),
                    None => eprintln!(
                        "Warning: Could not restore model {provider}/{model_id}. Using {}/{}",
                        current.provider.0, current.id
                    ),
                }
            }
        }
        let level = saved
            .thinking_level
            .as_deref()
            .and_then(crate::thinking::parse_thinking_level);
        let effective = model.clone().unwrap_or_else(|| self.shared.model());
        let level = level.map(|level| {
            crate::thinking::clamp_thinking_level(
                crate::thinking::model_supports_thinking(&effective),
                level,
            )
        });
        self.shared.restore_selection(model, level);
    }

    async fn upstream_new_session(&mut self) -> Result<Option<Value>, String> {
        if self
            .extension_vetoed(ExtensionEvent::SessionBeforeSwitch {
                reason: pi_protocol::SessionBeforeSwitchReason::New,
                target_session_file: None,
            })
            .await
        {
            return Ok(Some(json!({ "cancelled": true })));
        }
        // Same abort-then-rebind shape as `switch_session`, and the wait
        // matters more here: the reset below rewrites the very history the
        // outgoing turn is still recording into.
        if let Some(id) = self.stop_in_flight_turn().await? {
            self.writer
                .write_response(&Response::error(
                    Some(id),
                    JsonRpcError::internal("turn aborted by new_session"),
                ))
                .await
                .map_err(|err| err.to_string())?;
        }
        self.emit_extension_event(ExtensionEvent::SessionShutdown {
            reason: SessionShutdownReason::New,
            target_session_file: None,
        })
        .await;
        self.queues.clear_all();
        self.shared.reset_messages();
        self.session_id = session_store::new_session_id();
        // Only meaningful when a session directory exists; with none, the
        // session stays in memory and `new_session` just clears it.
        if self.session_dir.is_some() {
            self.open_fresh_session()
                .map_err(|err| format!("new_session: {err}"))?;
            self.shared.set_auto_compaction(true);
        }
        self.sync_agent_history().await;
        self.emit_extension_event(ExtensionEvent::session_start_with(
            pi_protocol::SessionStartReason::New,
            None,
        ))
        .await;
        Ok(Some(json!({ "cancelled": false })))
    }

    /// Push one session-layer event onto the same stream the agent's own
    /// events use.
    ///
    /// Compaction brackets are not `AgentEvent`s the loop produces — the
    /// session layer does — so they need an explicit emit. Sending them
    /// through the same writer is what makes a client see them in the
    /// order they happened, rather than having to infer them from the
    /// `compact` response.
    async fn emit_session_event(&self, event: AgentEvent) -> Result<(), String> {
        let usage = self.shared.usage();
        for payload in agent_event_to_json(&event, self.shared.turns(), usage) {
            self.writer
                .write_notification("event", payload)
                .await
                .map_err(|err| err.to_string())?;
        }
        Ok(())
    }

    /// Stop the in-flight turn and wait until it has released the agent.
    ///
    /// Three verbs rewrite session-wide state and therefore may not run
    /// underneath a live turn: `compact`, which replaces the history
    /// (`agent-session.ts:1968`), `switch_session`, which replaces the
    /// session (`agent-session-runtime.ts:167`), and `new_session`, which
    /// does both. Upstream implements all three the same way — an
    /// `await this.abort()` at the top of the runtime call — so a client
    /// asking for any of them mid-turn stops the turn rather than being
    /// refused. The stop is the same one the `abort` verb performs, down to
    /// the `turn_end` a waiting client needs to see.
    ///
    /// The wait is the part `abort` does not need: the caller is about to
    /// take the agent lock and rewrite what the turn was working on, so the
    /// task has to be finished, not merely told to stop.
    ///
    /// Returns the aborted turn's deferred request id, which a caller may
    /// owe a response.
    async fn stop_in_flight_turn(&mut self) -> Result<Option<Value>, String> {
        let Some(task) = self.current.take() else {
            return Ok(None);
        };
        task.cancel.store(true, Ordering::SeqCst);
        task.abort.abort();
        self.extensions.set_agent_busy(false);
        self.flush_pending_bash().await;
        let turn = self.shared.bump_turn();
        self.writer
            .write_notification(
                "event",
                json!({
                    "type": "turn_end",
                    "turn": turn,
                    "usage": Usage::default(),
                    "stop_reason": StopReason::Aborted,
                    "tool_results": 0,
                }),
            )
            .await
            .map_err(|err| err.to_string())?;
        while !task.abort.is_finished() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Ok(task.request_id)
    }

    /// `compact` (`rpc-mode.ts:535`).
    ///
    /// Compaction rewrites the in-memory history the next turn is built
    /// from, so the same [`crate::compaction::compact`] the interactive
    /// driver calls is used here rather than a second implementation.
    async fn upstream_compact(&mut self, command: &Command) -> Result<Option<Value>, String> {
        self.stop_in_flight_turn().await?;
        let messages = self.shared.messages();
        if messages.is_empty() {
            return Err("compact: nothing to compact".to_string());
        }
        let custom = command
            .optional_string("customInstructions")
            .map(str::to_string);
        let model = self.shared.model();
        // Upstream: a manual compaction uses the configured token
        // thresholds and ignores the `enabled` toggle.
        // `compaction.modelOverrides["provider/id"]` for the active model.
        let mut settings =
            crate::compaction::settings_for_model(self.shared.compaction_settings(), &model);
        settings.enabled = true;
        let env = CompactionEnv {
            extensions: Some(self.extensions.clone()),
            stream_fn: self.stream_fn.clone(),
            retry: Some(self.shared.retry_policy()),
        };
        // Upstream `session_before_compact`: a handler may cancel or supply
        // the compaction result itself.
        let preset = match compaction::plan(
            &env,
            pi_protocol::CompactReason::Manual,
            false,
            custom.as_deref(),
            &messages,
            settings,
        )
        .await
        {
            compaction::Plan::Cancelled => return Err("Compaction cancelled".to_string()),
            compaction::Plan::Run { preset } => preset,
        };
        let reason = pi_agent_core::CompactionReason::Manual;
        self.emit_session_event(AgentEvent::CompactionStart { reason })
            .await?;
        let compaction = match compaction::execute(
            &env,
            pi_protocol::CompactReason::Manual,
            false,
            preset,
            &messages,
            &model,
            settings,
            custom.as_deref(),
            None,
        )
        .await
        {
            compaction::Outcome::Compacted(compaction) => compaction,
            failed @ (compaction::Outcome::NothingToCompact | compaction::Outcome::Failed(_)) => {
                // The bracket has to close even on failure, or a consumer
                // tracking "compaction in progress" waits forever.
                self.emit_session_event(AgentEvent::CompactionEnd {
                    reason,
                    result: None,
                    aborted: false,
                })
                .await?;
                return Err(match failed {
                    compaction::Outcome::Failed(error) => format!("compact: {error}"),
                    _ => format!(
                        "compact: {}",
                        crate::compaction::CompactionError::NothingToCompact
                    ),
                });
            }
        };
        let summary = compaction.summary.clone();
        let tokens_before = compaction.tokens_before;
        let read_files = compaction.read_files.clone();
        let modified_files = compaction.modified_files.clone();
        let landed = compaction::land(
            &env,
            pi_protocol::CompactReason::Manual,
            compaction,
            messages.len(),
        )
        .await;
        // The agent carries the conversation the next prompt is built
        // from. Rewriting only the shared mirror would report a compacted
        // session to `get_messages` while the model still saw the whole
        // history — the summary would be a claim, not a change.
        *self.shared.messages.lock() = landed.history.clone();
        self.agent.lock().await.state_mut().messages = landed.history;

        // The entry has to reach the session file, not just the event
        // stream: without it a resumed session replays the uncompacted
        // history and the summary the client was told about is lost.
        self.shared.append_entry(landed.entry.clone());
        self.emit_session_event(AgentEvent::EntryAppended {
            entry: landed.entry.clone(),
        })
        .await?;
        self.emit_session_event(AgentEvent::CompactionEnd {
            reason,
            result: Some(landed.entry),
            aborted: false,
        })
        .await?;
        Ok(Some(json!({
            "summary": summary,
            "tokensBefore": tokens_before,
            "readFiles": read_files,
            "modifiedFiles": modified_files,
        })))
    }

    /// Replace the agent's conversation with the shared mirror.
    ///
    /// The two hold the same history by construction — every prompt, turn
    /// result and switch writes both — so a verb that rewrites one has to
    /// rewrite the other or the next turn is built from a history the
    /// client can no longer see.
    async fn sync_agent_history(&self) {
        self.agent.lock().await.state_mut().messages = self.shared.messages();
    }

    /// Record the runs held back while a turn streamed
    /// (`_flushPendingBashMessages`). Called wherever a turn ends.
    async fn flush_pending_bash(&mut self) {
        let pending = std::mem::take(&mut *self.shared.pending_bash.lock());
        if pending.is_empty() {
            return;
        }
        let mut changed = false;
        for bash in pending {
            changed |= self.shared.commit_bash_message(bash);
        }
        if changed {
            self.sync_agent_history().await;
        }
    }

    /// `bash` (`rpc-mode.ts:571`).
    ///
    /// Runs the command through the real shell (no model involvement) and
    /// records the result the way upstream's `recordBashResult` does, so
    /// `get_messages` and `get_session_stats` see it.
    async fn upstream_bash(&mut self, command: &Command) -> Result<Option<Value>, String> {
        let cmd = command.string_field("command")?.to_string();
        if cmd.trim().is_empty() {
            return Err("bash: \"command\" must be non-empty".to_string());
        }
        let exclude_from_context = command
            .params
            .get("excludeFromContext")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // Upstream `emitUserBash`: a handler may answer with a `{ result }`
        // that replaces the execution (`operations` overrides are not
        // supported, see `user_bash_override`).
        let overridden = crate::extensions::lifecycle::user_bash_override(
            &self.extensions,
            &cmd,
            exclude_from_context,
            &self.cwd,
        )
        .await;
        let result = match overridden {
            Some(custom) => json!({
                "output": custom.get("output").cloned().unwrap_or_else(|| json!("")),
                "exitCode": custom.get("exitCode").cloned().unwrap_or(Value::Null),
                "cancelled": custom.get("cancelled").and_then(Value::as_bool).unwrap_or(false),
                "truncated": custom.get("truncated").and_then(Value::as_bool).unwrap_or(false),
                "fullOutputPath": custom.get("fullOutputPath").cloned().unwrap_or(Value::Null),
            }),
            None => {
                self.shared.bash_cancel.store(false, Ordering::SeqCst);
                self.shared.bash_running.store(true, Ordering::SeqCst);
                // Upstream `bash_execution_update`: each output chunk is
                // announced as it is produced, tagged with the request id.
                let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
                let run = crate::tools::execute_bash_command_streaming(
                    &cmd,
                    Some(&self.cwd),
                    crate::tools::AbortLike::from_flag(self.bash_flag()),
                    Some(Box::new(move |chunk: &str| {
                        let _ = chunk_tx.send(chunk.to_string());
                    })),
                );
                let forward = async {
                    while let Some(delta) = chunk_rx.recv().await {
                        let _ = self
                            .emit_session_event(AgentEvent::BashExecutionUpdate {
                                id: command.id.clone(),
                                delta,
                            })
                            .await;
                    }
                };
                let (outcome, ()) = tokio::join!(run, forward);
                self.shared.bash_running.store(false, Ordering::SeqCst);
                let cancelled = self.shared.bash_cancel.swap(false, Ordering::SeqCst);
                let outcome = outcome.map_err(|err| format!("bash: {err}"))?;
                let exit_code = if cancelled {
                    None
                } else {
                    Some(outcome.exit_code)
                };
                json!({
                    "output": outcome.output,
                    "exitCode": exit_code,
                    "cancelled": cancelled,
                    "truncated": outcome.truncated,
                    "fullOutputPath": outcome.full_output_path,
                })
            }
        };
        let bash = pi_protocol::BashExecutionMessage {
            command: cmd,
            output: result["output"].as_str().unwrap_or_default().to_string(),
            exit_code: result["exitCode"]
                .as_i64()
                .and_then(|code| i32::try_from(code).ok()),
            cancelled: result["cancelled"].as_bool().unwrap_or(false),
            truncated: result["truncated"].as_bool().unwrap_or(false),
            full_output_path: result["fullOutputPath"].as_str().map(str::to_string),
            timestamp: chrono::Utc::now().timestamp_millis(),
            exclude_from_context,
        };
        // While a turn streams, a message added now would land between a
        // tool call and its result; hold it until the turn is over.
        if self.current.is_some() {
            self.shared.pending_bash.lock().push(bash);
        } else if self.shared.commit_bash_message(bash) {
            self.sync_agent_history().await;
        }
        Ok(Some(result))
    }

    /// The shared flag [`crate::tools::AbortLike`] wraps, so `abort_bash`
    /// can stop a `bash` that is already running.
    fn bash_flag(&self) -> Arc<AtomicBool> {
        self.shared.bash_cancel.clone()
    }

    /// `abort_bash` (`rpc-mode.ts:586`). Killing the shell is the
    /// executor's job; this records the request so a `bash` in flight
    /// reports `cancelled` when it returns.
    fn upstream_abort_bash(&self) -> Result<Option<Value>, String> {
        if self.shared.bash_running.load(Ordering::SeqCst) {
            self.shared.bash_cancel.store(true, Ordering::SeqCst);
        }
        Ok(None)
    }

    /// `get_session_stats` in upstream's `SessionStats` shape
    /// (`agent-session.ts:4213`).
    ///
    /// Like upstream, counts, tokens and cost are summed over **every**
    /// stored entry (history a compaction dropped from context still
    /// counts, and so does a resumed session's earlier usage). Without a
    /// session file the in-memory log and the usage the event pump
    /// accumulated stand in.
    fn session_stats(&self) -> Value {
        use crate::commands::session_info::SessionStats;
        let stored = self
            .session_path
            .as_deref()
            .filter(|path| path.exists())
            .and_then(|path| {
                let store = session_store::load_store(path).ok()?;
                let branch = session_store::read_session(path).ok().flatten()?.1;
                Some((store, branch))
            });
        let (stats, branch) = match &stored {
            Some((store, branch)) => (
                SessionStats::from_flat_entries(store.entries.iter().map(|entry| &entry.entry)),
                Some(branch.as_slice()),
            ),
            None => {
                let messages = self.shared.messages();
                let mut stats = SessionStats {
                    total_messages: messages.len(),
                    ..SessionStats::default()
                };
                for message in &messages {
                    match message.role {
                        Role::User => stats.user_messages += 1,
                        Role::Assistant => {
                            stats.assistant_messages += 1;
                            stats.tool_calls += message
                                .content
                                .iter()
                                .filter(|block| matches!(block, Content::ToolCall(_)))
                                .count();
                        }
                        Role::Tool => stats.tool_results += 1,
                        Role::System => {}
                    }
                }
                // Included bash runs sit in the log as user messages;
                // upstream counts them as `bashExecution`, not as user
                // messages, and counts the `!!` ones in the total too.
                let mut context_texts: Vec<String> = Vec::new();
                for bash in self.shared.bash_messages() {
                    match bash.context_message() {
                        Some(_) => context_texts.push(bash.context_text()),
                        None => stats.total_messages += 1,
                    }
                }
                for message in &messages {
                    if message.role != Role::User {
                        continue;
                    }
                    let text =
                        crate::interactive::session_lifecycle::content_text(&message.content);
                    if let Some(index) = context_texts.iter().position(|known| *known == text) {
                        context_texts.swap_remove(index);
                        stats.user_messages = stats.user_messages.saturating_sub(1);
                    }
                }
                let usage = self.shared.usage();
                stats.input = u64::from(usage.input);
                stats.output = u64::from(usage.output);
                stats.cache_read = u64::from(usage.cache_read);
                stats.cache_write = u64::from(usage.cache_write);
                stats.cost = usage.cost.total;
                (stats, None)
            }
        };
        let mut value = json!({
            "sessionFile": self
                .session_path
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            "sessionId": &self.session_id,
            "userMessages": stats.user_messages,
            "assistantMessages": stats.assistant_messages,
            "toolCalls": stats.tool_calls,
            "toolResults": stats.tool_results,
            "totalMessages": stats.total_messages,
            "tokens": {
                "input": stats.input,
                "output": stats.output,
                "cacheRead": stats.cache_read,
                "cacheWrite": stats.cache_write,
                "total": stats.total_tokens(),
            },
            "cost": stats.cost,
        });
        if let Some(usage) = self.context_usage(branch) {
            value["contextUsage"] = usage;
        }
        value
    }

    /// `getContextUsage` (`agent-session.ts:4267`): the context window of the
    /// active model and how much of it the current branch fills.
    ///
    /// The count is the last usable assistant usage plus an estimate of what
    /// followed it. After a compaction the usage of earlier assistants
    /// describes the old context, so with no assistant reply since, the
    /// size is unknown (`tokens: null`) until the next response.
    fn context_usage(&self, branch: Option<&[pi_protocol::SessionEntry]>) -> Option<Value> {
        use pi_protocol::{SessionEntry, StopReason};
        let window = self.shared.model().context_window;
        if window == 0 {
            return None;
        }
        let tokens: Option<u32> = match branch {
            Some(entries) => {
                let compacted = entries
                    .iter()
                    .rposition(|entry| matches!(entry, SessionEntry::Compaction { .. }));
                let start = compacted.map_or(0, |index| index + 1);
                let last_usage = entries[start..].iter().rposition(|entry| {
                    matches!(entry, SessionEntry::AssistantMessage(message)
                        if !matches!(message.stop_reason, StopReason::Aborted | StopReason::Error)
                            && crate::compaction::calculate_context_tokens(&message.usage) > 0)
                });
                match (last_usage, compacted) {
                    (Some(index), _) => {
                        let index = start + index;
                        let SessionEntry::AssistantMessage(message) = &entries[index] else {
                            return None;
                        };
                        let trailing = session_store::entries_to_messages(&entries[index + 1..]);
                        Some(crate::compaction::context_tokens_with_trailing(
                            &message.usage,
                            &trailing,
                        ))
                    }
                    (None, Some(_)) => None,
                    (None, None) => Some(crate::compaction::estimate_context_tokens(
                        &session_store::entries_to_messages(entries),
                    )),
                }
            }
            None => Some(crate::compaction::estimate_context_tokens(
                &self.shared.messages(),
            )),
        };
        Some(json!({
            "tokens": tokens,
            "contextWindow": window,
            "percent": tokens.map(|tokens| f64::from(tokens) / f64::from(window) * 100.0),
        }))
    }

    /// `export_html` (`rpc-mode.ts:600`).
    fn upstream_export_html(&self, command: &Command) -> Result<Option<Value>, String> {
        let messages = self.shared.messages();
        if messages.is_empty() {
            return Err("export_html: the session has no messages".to_string());
        }
        let data = crate::export::session_data_from_messages(
            &self.session_id,
            &self.cwd,
            &messages,
            self.export_system_prompt.as_deref(),
            &self.tool_definitions,
            None,
        );
        let output = command.optional_string("outputPath").map(PathBuf::from);
        let path = crate::export::export_active_session_html(&data, output.as_deref(), None)
            .map_err(|err| format!("export_html: {err}"))?;
        Ok(Some(json!({ "path": path.to_string_lossy() })))
    }

    /// Attach the session the CLI selected, replaying its history — the
    /// startup half of `switch_session`, with no turn to stop.
    async fn attach_startup_session(&mut self, path: &Path) -> Result<(), String> {
        let (header, entries) = session_store::read_session(path)?
            .ok_or_else(|| format!("{} is not a session file", path.display()))?;
        if let Some(kind) = session_store::kind_of(path) {
            self.storage = kind;
        }
        self.session_id = header.id.clone();
        self.session_path = Some(path.to_path_buf());
        self.attach_transcript(path);
        for message in crate::session_store::entries_to_messages(&entries) {
            self.shared.push_message(message);
        }
        self.sync_agent_history().await;
        Ok(())
    }

    /// `switch_session` (`rpc-mode.ts:605`).
    async fn upstream_switch_session(
        &mut self,
        command: &Command,
    ) -> Result<Option<Value>, String> {
        let raw = command.string_field("sessionPath")?;
        let path = PathBuf::from(raw);
        let (header, entries) = session_store::read_session(&path)
            .map_err(|err| format!("switch_session: {err}"))?
            .ok_or_else(|| format!("switch_session: {raw} is not a session file"))?;
        if self
            .extension_vetoed(ExtensionEvent::SessionBeforeSwitch {
                reason: pi_protocol::SessionBeforeSwitchReason::Resume,
                target_session_file: Some(raw.to_string()),
            })
            .await
        {
            return Ok(Some(json!({ "cancelled": true })));
        }
        // Upstream's `switchSession` runs `teardownCurrent` first, which is
        // `await this.session.abort()` (`agent-session-runtime.ts:167-170`),
        // so switching during a turn stops the turn. Refusing instead meant
        // the client had to abort and retry, and the turn's own tool results
        // were still being appended to the file it was about to leave.
        self.stop_in_flight_turn().await?;
        self.emit_extension_event(ExtensionEvent::SessionShutdown {
            reason: SessionShutdownReason::Resume,
            target_session_file: Some(raw.to_string()),
        })
        .await;
        self.queues.clear_all();
        self.shared.reset_messages();
        self.session_id = header.id.clone();
        self.session_path = Some(path.clone());
        self.attach_transcript(&path);
        // Replaying history into the in-memory log only: the entries are
        // already in the file, and appending them again would duplicate
        // every message of the resumed session.
        for message in crate::session_store::entries_to_messages(&entries) {
            self.shared.push_message(message);
        }
        self.sync_agent_history().await;
        self.emit_extension_event(ExtensionEvent::session_start_with(
            pi_protocol::SessionStartReason::Resume,
            None,
        ))
        .await;
        Ok(Some(json!({ "cancelled": false })))
    }

    /// `fork` (`rpc-mode.ts:613`) — start a new session from an earlier
    /// entry.
    ///
    /// The default `position: "before"` means `entryId` must name a *user
    /// message*: the fork happens at that message's parent, so the selected
    /// message itself is left out and can be sent again with different
    /// wording — which is the whole point of a fork. `position: "at"` (what
    /// `clone` uses) keeps the selected entry and everything before it, so
    /// the copied session is a prefix of this one that can be continued
    /// independently.
    async fn upstream_fork(&mut self, command: &Command) -> Result<Option<Value>, String> {
        let entry_id = command.string_field("entryId")?.to_string();
        let position = command
            .optional_string("position")
            .unwrap_or("before")
            .to_string();
        let store = self.saved_store()?;
        let Some(selected) = store
            .entries
            .iter()
            .find(|entry| entry.entry_id.as_deref() == Some(entry_id.as_str()))
        else {
            return Err(format!("Invalid entry ID for forking: {entry_id}"));
        };
        let (target_leaf_id, selected_text) = if position == "at" {
            (entry_id.clone(), None)
        } else {
            if !matches!(selected.entry, pi_protocol::SessionEntry::UserMessage(_)) {
                return Err(format!("Invalid entry ID for forking: {entry_id}"));
            }
            (selected.parent_entry_id.clone().unwrap_or_default(), {
                match &selected.entry {
                    pi_protocol::SessionEntry::UserMessage(message) => Some(
                        crate::interactive::session_lifecycle::content_text(&message.content),
                    ),
                    _ => None,
                }
            })
        };
        if self
            .extension_vetoed(ExtensionEvent::SessionBeforeFork {
                entry_id: entry_id.clone(),
                position: if position == "at" {
                    pi_protocol::ForkPosition::At
                } else {
                    pi_protocol::ForkPosition::Before
                },
            })
            .await
        {
            return Ok(Some(json!({ "text": selected_text, "cancelled": true })));
        }
        // Upstream reaches `teardownCurrent` from `fork` too
        // (`agent-session-runtime.ts:305`), so a fork during a turn stops the
        // turn before the new file is branched off it.
        self.stop_in_flight_turn().await?;
        self.queues.clear_all();
        let parent_id = self.session_id.clone();
        self.emit_extension_event(ExtensionEvent::SessionShutdown {
            reason: SessionShutdownReason::Fork,
            target_session_file: None,
        })
        .await;
        let Some(created) = self.branch_from(&target_leaf_id)? else {
            // No target leaf means "fork from before the first entry": an
            // empty session that inherits this one's cwd.
            let created = self.new_branched_session(None)?;
            self.announce_fork(&parent_id, &created.session_id, &entry_id)
                .await;
            return Ok(Some(json!({
                "text": selected_text,
                "cancelled": false,
                "sessionId": created.session_id,
                "sessionFile": created.path.to_string_lossy(),
            })));
        };
        self.announce_fork(&parent_id, &created.session_id, &entry_id)
            .await;
        Ok(Some(json!({
            "text": selected_text,
            "cancelled": false,
            "sessionId": created.session_id,
            "sessionFile": created.path.to_string_lossy(),
        })))
    }

    /// `session_fork` + `session_start` for the session a fork / clone
    /// produced.
    async fn announce_fork(&self, parent_id: &str, session_id: &str, entry_id: &str) {
        self.emit_extension_event(ExtensionEvent::SessionFork {
            session_id: session_id.to_string(),
            parent_id: parent_id.to_string(),
            entry_id: entry_id.to_string(),
        })
        .await;
        self.emit_extension_event(ExtensionEvent::session_start_with(
            pi_protocol::SessionStartReason::Fork,
            None,
        ))
        .await;
    }

    /// `clone` (`rpc-mode.ts:621`) — copy the session up to its current leaf.
    async fn upstream_clone(&mut self) -> Result<Option<Value>, String> {
        let store = self.saved_store()?;
        let Some(leaf_id) = store
            .entries
            .iter()
            .rev()
            .find_map(|entry| entry.entry_id.clone())
        else {
            return Err("Cannot clone session: no current entry selected".to_string());
        };
        if self
            .extension_vetoed(ExtensionEvent::SessionBeforeFork {
                entry_id: leaf_id.clone(),
                position: pi_protocol::ForkPosition::At,
            })
            .await
        {
            return Ok(Some(json!({ "cancelled": true })));
        }
        self.stop_in_flight_turn().await?;
        self.queues.clear_all();
        let parent_id = self.session_id.clone();
        self.emit_extension_event(ExtensionEvent::SessionShutdown {
            reason: SessionShutdownReason::Fork,
            target_session_file: None,
        })
        .await;
        let created = self
            .branch_from(&leaf_id)?
            .ok_or_else(|| "Clone did not produce a session".to_string())?;
        self.announce_fork(&parent_id, &created.session_id, &leaf_id)
            .await;
        Ok(Some(json!({
            "cancelled": false,
            "sessionId": created.session_id,
            "sessionFile": created.path.to_string_lossy(),
        })))
    }

    /// [`Self::current_store`] for `fork` / `clone`, which upstream refuses
    /// until the session has been saved. Upstream writes the file when the
    /// first assistant message arrives, so a file holding none is unsaved
    /// (`agent-session-runtime.ts` `fork`).
    fn saved_store(&self) -> Result<pi_session::SessionStore, String> {
        let store = self.current_store()?;
        let has_assistant = store
            .entries
            .iter()
            .any(|row| matches!(row.entry, pi_protocol::SessionEntry::AssistantMessage(_)));
        if !has_assistant {
            return Err(
                "This session has not been saved yet. Send a message before cloning or forking it."
                    .to_string(),
            );
        }
        Ok(store)
    }

    /// The entries already stored in the session this server is attached to.
    fn current_store(&self) -> Result<pi_session::SessionStore, String> {
        let Some(path) = self.session_path.as_ref() else {
            return Err("this session has not been saved yet".to_string());
        };
        if !path.exists() {
            return Err(
                "This session has not been saved yet. Send a message before cloning or forking it."
                    .to_string(),
            );
        }
        crate::commands::tree::load(path).map_err(|err| err.to_string())
    }

    /// `get_fork_messages` (`agent-session.ts:3337`).
    ///
    /// Every user message with non-empty text, in entry order — the same
    /// list `/fork`'s picker offers, built from the same entries, so the
    /// two cannot offer different forks.
    fn fork_messages(&self) -> Vec<Value> {
        let Ok(store) = self.current_store() else {
            // An unsaved session has no entries to fork from.
            return Vec::new();
        };
        store
            .entries
            .iter()
            .filter_map(|entry| {
                let pi_protocol::SessionEntry::UserMessage(message) = &entry.entry else {
                    return None;
                };
                let text = crate::interactive::session_lifecycle::content_text(&message.content);
                if text.is_empty() {
                    return None;
                }
                Some(json!({
                    "entryId": entry.entry_id.clone()?,
                    "text": text,
                }))
            })
            .collect()
    }

    /// Branch this session into a new file at `target_leaf_id`
    /// (`SessionManager.createBranchedSession`), and rebind the server to it.
    fn branch_from(&mut self, target_leaf_id: &str) -> Result<Option<CreatedSession>, String> {
        let Some(directory) = self.session_dir.clone() else {
            return Err("fork: the session directory is not configured".to_string());
        };
        let Some(source) = self.session_path.clone() else {
            return Err("fork: this session has not been saved yet".to_string());
        };
        let created = if target_leaf_id.is_empty() || target_leaf_id == "root" {
            self.new_branched_session(Some(&source))?
        } else {
            crate::commands::tree::fork_session(
                &directory,
                &source,
                &self.session_id,
                target_leaf_id,
            )
            .map_err(|err| format!("fork: {err}"))?
        };
        self.adopt_branched(&created);
        Ok(Some(created))
    }

    /// An empty session that records where it came from — a fork from
    /// before the first entry.
    fn new_branched_session(&self, parent: Option<&Path>) -> Result<CreatedSession, String> {
        let Some(directory) = self.session_dir.clone() else {
            return Err("fork: the session directory is not configured".to_string());
        };
        std::fs::create_dir_all(&directory)
            .map_err(|err| format!("fork: creating {}: {err}", directory.display()))?;
        let session_id = crate::commands::session::new_session_id();
        let header = crate::session_store::SessionHeader {
            parent_session: parent.map(|path| path.display().to_string()),
            ..crate::session_store::SessionHeader::new(session_id.clone(), Path::new(&self.cwd))
        };
        let path = directory.join(crate::session_store::session_file_name(
            self.storage,
            &crate::session_store::iso_timestamp_now(),
            &session_id,
        ));
        crate::session_store::create_session(&path, self.storage, &header)
            .map_err(|err| format!("fork: {err}"))?;
        Ok(CreatedSession {
            path,
            session_id,
            entries: 0,
        })
    }

    /// Point the server at a freshly branched session: the conversation
    /// restarts empty, because the new file holds only the copied prefix
    /// whose replay is the caller's next `get_entries`.
    fn adopt_branched(&mut self, created: &CreatedSession) {
        self.session_id = created.session_id.clone();
        self.session_path = Some(created.path.clone());
        self.attach_transcript(&created.path);
        self.shared.reset_messages();
        if let Ok(store) = crate::commands::tree::load(&created.path) {
            for message in crate::session_store::entries_to_messages(
                &store
                    .entries
                    .iter()
                    .map(|entry| entry.entry.clone())
                    .collect::<Vec<_>>(),
            ) {
                self.shared.push_message(message);
            }
        }
    }

    /// `get_entries` (`rpc-mode.ts:638`).
    fn upstream_get_entries(&self, command: &Command) -> Result<Option<Value>, String> {
        let entries = self.wire_entries();
        let leaf_id = entries
            .last()
            .and_then(|entry| entry.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let entries = match command.optional_string("since") {
            Some(since) => {
                let index = entries
                    .iter()
                    .position(|entry| entry.get("id").and_then(Value::as_str) == Some(since))
                    .ok_or_else(|| format!("get_entries: entry not found: {since}"))?;
                entries[(index + 1)..].to_vec()
            }
            None => entries,
        };
        Ok(Some(json!({ "entries": entries, "leafId": leaf_id })))
    }

    /// `get_tree` (`rpc-mode.ts:651`): `SessionManager.getTree()` over the
    /// session's real entries — roots are entries with no (known) parent,
    /// children are ordered oldest first, and each node carries the label
    /// the latest `label` entry gave it.
    fn upstream_get_tree(&self, _command: &Command) -> Result<Option<Value>, String> {
        let entries = self.wire_entries();
        let leaf_id = entries
            .last()
            .and_then(|entry| entry.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        Ok(Some(
            json!({ "tree": build_session_tree(&entries), "leafId": leaf_id }),
        ))
    }

    /// `set_session_name` (`rpc-mode.ts:661`).
    fn upstream_set_session_name(&mut self, command: &Command) -> Result<Option<Value>, String> {
        let name = command.string_field("name")?.trim().to_string();
        if name.is_empty() {
            return Err("Session name cannot be empty".to_string());
        }
        self.shared.set_session_name(name.clone());
        if let Some(dir) = self.session_dir.clone() {
            let entry = pi_protocol::SessionEntry::Extension {
                extension: "session".to_string(),
                kind: "session_name".to_string(),
                payload: json!({ "name": name }),
            };
            session_store::append_entry(&dir, self.storage, self.session_path.as_deref(), &entry)
                .map_err(|err| format!("set_session_name: {err}"))?;
        }
        Ok(None)
    }

    /// `get_messages`: the conversation as upstream `AgentMessage`s.
    ///
    /// The in-memory log has no usage, stop reason or timestamps, so when the
    /// saved session holds the same conversation (same roles in the same
    /// order) its stored messages are reported instead; otherwise (no file,
    /// or the log diverged after a compaction) the log is projected.
    fn wire_messages(&self) -> Vec<Value> {
        let messages = self.shared.messages();
        let projected = super::events::messages_to_wire(&messages);
        let Some(path) = self.session_path.as_ref().filter(|path| path.exists()) else {
            return projected;
        };
        let Ok(entries) = session_store::wire_entries(path) else {
            return projected;
        };
        let stored: Vec<Value> = entries
            .iter()
            .filter(|entry| entry.get("type").and_then(Value::as_str) == Some("message"))
            .filter_map(|entry| entry.get("message").cloned())
            .collect();
        let role_of = |message: &Value| {
            message
                .get("role")
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        let same_conversation = stored.len() == projected.len()
            && stored
                .iter()
                .zip(&projected)
                .all(|(stored, projected)| role_of(stored) == role_of(projected));
        if same_conversation {
            stored
        } else {
            projected
        }
    }

    /// The session's entries as upstream wire entries.
    ///
    /// A saved session answers with the entries (and ids) on disk — the ids
    /// `fork` accepts, compaction / model-change / label entries included.
    /// A session with no file (`--no-session`) has only the in-memory log,
    /// so that is projected into a linear chain.
    fn wire_entries(&self) -> Vec<Value> {
        if let Some(path) = self.session_path.as_ref().filter(|path| path.exists()) {
            if let Ok(entries) = session_store::wire_entries(path) {
                return entries;
            }
        }
        let messages = self.shared.messages();
        let mut parent: Option<String> = None;
        let mut out = Vec::new();
        for message in &messages {
            let entry = crate::session_store::entry_from_message(message);
            let wire = session_store::jsonl::to_wire_entry(&entry, &mut parent);
            match serde_json::to_value(&wire) {
                Ok(value) => out.push(value),
                Err(_) => continue,
            }
        }
        out
    }

    async fn upstream_reply(
        &self,
        id: Option<Value>,
        command: &str,
        result: Result<Option<Value>, String>,
    ) -> Result<(), RpcServerError> {
        self.writer
            .write_value(&self.writer.dialect.reply(id.as_ref(), command, result))
            .await
    }

    async fn respond(
        &self,
        expects_response: bool,
        response: Response,
    ) -> Result<(), RpcServerError> {
        if expects_response {
            self.writer.write_response(&response).await?;
        }
        Ok(())
    }

    // -- methods ----------------------------------------------------------

    async fn handle_prompt(
        &mut self,
        expects_response: bool,
        id: Option<Value>,
        params: Option<Value>,
    ) -> Result<(), RpcServerError> {
        let parsed: PromptParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
            Ok(parsed) => parsed,
            Err(err) => {
                return self
                    .respond(
                        expects_response,
                        Response::error(id, JsonRpcError::invalid_params(format!("prompt: {err}"))),
                    )
                    .await;
            }
        };

        if parsed.text.trim().is_empty() {
            return self
                .respond(
                    expects_response,
                    Response::error(
                        id,
                        JsonRpcError::invalid_params("prompt: \"text\" must be non-empty"),
                    ),
                )
                .await;
        }

        let reply = if expects_response {
            PromptReply::JsonRpc(id.unwrap_or(Value::Null))
        } else {
            PromptReply::None
        };
        self.begin_prompt(reply, parsed.text, None).await
    }

    async fn handle_abort(
        &mut self,
        expects_response: bool,
        id: Option<Value>,
    ) -> Result<(), RpcServerError> {
        match self.current.take() {
            Some(task) => {
                task.cancel.store(true, Ordering::SeqCst);
                task.abort.abort();
                self.extensions.set_agent_busy(false);
                self.flush_pending_bash().await;
                self.respond(
                    expects_response,
                    Response::success(id, json!({"aborted": true})),
                )
                .await?;
                // Tell the client the turn boundary it is waiting for.
                let turn = self.shared.bump_turn();
                self.writer
                    .write_notification(
                        "event",
                        json!({
                            "type": "turn_end",
                            "turn": turn,
                            "usage": Usage::default(),
                            "stop_reason": StopReason::Aborted,
                            "tool_results": 0,
                        }),
                    )
                    .await
            }
            None => {
                // Idempotent: aborting with nothing running is a success.
                self.respond(
                    expects_response,
                    Response::success(id, json!({"aborted": false})),
                )
                .await
            }
        }
    }

    async fn handle_get_state(
        &mut self,
        expects_response: bool,
        id: Option<Value>,
    ) -> Result<(), RpcServerError> {
        let state = json!({
            "model": self.shared.model(),
            "messages": self.shared.messages(),
            "sessionId": &self.session_id,
            // Upstream `RpcSessionState.thinkingLevel` is a required field
            // (`modes/rpc/rpc-types.ts:98`); the agent already runs at a
            // concrete level, so report it rather than leaving callers to
            // infer it.
            "thinkingLevel": crate::thinking::level_label(self.shared.thinking_level()),
        });
        self.respond(expects_response, Response::success(id, state))
            .await
    }

    async fn handle_set_model(
        &mut self,
        expects_response: bool,
        id: Option<Value>,
        params: Option<Value>,
    ) -> Result<(), RpcServerError> {
        let parsed: SetModelParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
            Ok(parsed) => parsed,
            Err(err) => {
                return self
                    .respond(
                        expects_response,
                        Response::error(
                            id,
                            JsonRpcError::invalid_params(format!("setModel: {err}")),
                        ),
                    )
                    .await;
            }
        };

        let Some(model) = resolve_model(&self.models, &parsed) else {
            return self
                .respond(
                    expects_response,
                    Response::error(
                        id,
                        JsonRpcError::invalid_params(format!(
                            "setModel: unknown model ({})",
                            parsed.describe()
                        )),
                    ),
                )
                .await;
        };

        self.shared.set_model(model.clone());
        self.respond(
            expects_response,
            Response::success(id, json!({"model": model})),
        )
        .await
    }

    // -- turn lifecycle ---------------------------------------------------

    fn spawn_turn(
        &self,
        generation: u64,
        request_id: Option<Value>,
        text: String,
        started: Option<(PromptContext, PromptReply)>,
    ) -> TurnTask {
        let cancel = Arc::new(AtomicBool::new(false));
        // `ctx.isIdle()` / `ctx.waitForIdle()` read this.
        self.extensions.set_agent_busy(true);
        let handle = tokio::spawn(run_turn(
            TurnDeps {
                agent: self.agent.clone(),
                writer: self.writer.clone(),
                shared: self.shared.clone(),
                done_tx: self.done_tx.clone(),
                stream_fn: self.stream_fn.clone(),
                extensions: self.extensions.clone(),
            },
            generation,
            cancel.clone(),
            text,
            started,
        ));
        TurnTask {
            generation,
            request_id,
            cancel,
            abort: handle.abort_handle(),
        }
    }

    /// Handle a turn completion (or the disappearance of the turn task).
    async fn handle_done(&mut self, finished: Option<TurnFinished>) -> Result<(), RpcServerError> {
        let Some(finished) = finished else {
            // Task vanished without reporting (panic or abort).
            self.current = None;
            self.extensions.set_agent_busy(false);
            self.flush_pending_bash().await;
            return Ok(());
        };

        // Discard completions from a turn we already abandoned.
        if self.current.as_ref().map(|task| task.generation) != Some(finished.generation) {
            return Ok(());
        }
        let task = self.current.take().expect("current checked above");
        self.extensions.set_agent_busy(false);
        self.flush_pending_bash().await;

        let Some(id) = task.request_id else {
            return Ok(());
        };
        let response = match finished.error {
            Some(message) => Response::error(Some(id), JsonRpcError::internal(message)),
            None => Response::success(
                Some(id),
                json!({
                    "turn": finished.turn,
                    "stopReason": finished.stop_reason,
                }),
            ),
        };
        self.writer.write_response(&response).await
    }

    /// After EOF, wait for the in-flight turn so its events reach stdout.
    async fn drain_in_flight(
        &mut self,
        done_rx: &mut mpsc::UnboundedReceiver<TurnFinished>,
    ) -> Result<(), RpcServerError> {
        let Some(generation) = self.current.as_ref().map(|task| task.generation) else {
            return Ok(());
        };
        while let Some(finished) = done_rx.recv().await {
            if finished.generation == generation {
                self.handle_done(Some(finished)).await?;
                break;
            }
        }
        self.current = None;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Turn worker
// ---------------------------------------------------------------------------

/// The handles a turn borrows from the server.
///
/// Bundled so the worker's own signature lists only what is specific to
/// this turn rather than growing a parameter every time the server gains
/// a collaborator.
#[derive(Clone)]
struct TurnDeps {
    agent: Arc<AsyncMutex<Agent>>,
    writer: Writer,
    shared: Arc<SharedState>,
    done_tx: mpsc::UnboundedSender<TurnFinished>,
    /// The agent's own streaming implementation, reused for the
    /// summarization call an automatic compaction makes.
    stream_fn: SharedStreamFn,
    extensions: Arc<ExtensionRuntime>,
}

/// Drive one prompt: subscribe, run the agent, pump events, report back.
///
/// `steer` / `follow_up` messages are not handled here: they are pushed onto
/// the agent's own queues ([`AgentQueues`]), and the loop injects steering
/// at each turn boundary and follow-ups once it would otherwise stop, all
/// inside this one run. Each injected message arrives as an
/// [`AgentEvent::UserMessage`], which is where it is recorded.
async fn run_turn(
    deps: TurnDeps,
    generation: u64,
    cancel: Arc<AtomicBool>,
    text: String,
    mut started: Option<(PromptContext, PromptReply)>,
) {
    let TurnDeps {
        agent,
        writer,
        shared,
        done_tx,
        stream_fn,
        extensions,
    } = deps;

    let mut guard = agent.lock().await;
    // Apply any model / thinking switch queued by `setModel` /
    // `set_thinking_level` before this turn.
    guard.set_model(shared.model());
    guard.set_thinking_level(shared.thinking_level());
    let mut events = guard.subscribe();

    // Every `UserMessage` event is recorded as it arrives: the prompt's own
    // (after any pre-request compaction has rewritten the history) and the
    // queued messages the loop injects.
    let mut cursor = EventCursor::default();
    let mut error: Option<String> = None;
    // When a stdout write fails the consumer is gone: stop pumping, mark
    // the shared flag, and fall through to report so the server loop can
    // terminate instead of hanging on the drain channel.
    let mut write_failed = false;

    {
        // Pre-request compaction, overflow recovery and queue continuation
        // are shared with print mode (`agent_session::run`); their compaction
        // events arrive on `events` like any other.
        let run_config = RunConfig {
            env: CompactionEnv {
                extensions: Some(extensions),
                stream_fn,
                retry: Some(shared.retry_policy()),
            },
            settings: shared.compaction_settings(),
        };
        let prompt = run_prompt(&mut guard, &run_config, vec![Content::text(text)]);
        tokio::pin!(prompt);
        loop {
            tokio::select! {
                biased;
                result = &mut prompt => {
                    if let Err(err) = result {
                        error = Some(err.to_string());
                    }
                    break;
                }
                event = events.recv() => {
                    match event {
                        Some(event) => {
                            if cancel.load(Ordering::SeqCst) {
                                break;
                            }
                            // Upstream answers `prompt` once the run is
                            // prepared, right before the loop starts and
                            // polls steering. `agent_start` is emitted at
                            // that edge, so the reply goes out ahead of it.
                            if matches!(event, AgentEvent::AgentStart) {
                                if let Some((ctx, reply)) = started.take() {
                                    ctx.reply(&reply, "prompt", Ok(json!({ "disposition": "started" })))
                                        .await;
                                }
                            }
                            if emit_agent_event(&writer, &shared, &event, &mut cursor)
                                .await
                                .is_err()
                            {
                                write_failed = true;
                                break;
                            }
                        }
                        None => break,
                    }
                }
            }
        }
    }

    // A run that ended before `agent_start` still owes its reply.
    if let Some((ctx, reply)) = started.take() {
        ctx.reply(&reply, "prompt", Ok(json!({ "disposition": "started" })))
            .await;
    }

    // Drain anything the agent emitted before returning.
    if !write_failed {
        while let Ok(event) = events.try_recv() {
            if emit_agent_event(&writer, &shared, &event, &mut cursor)
                .await
                .is_err()
            {
                write_failed = true;
                break;
            }
        }
    }

    drop(guard);

    if write_failed {
        shared.mark_write_failed();
    } else if let Some(message) = error.as_ref() {
        if writer
            .write_notification("event", json!({"type": "error", "message": message}))
            .await
            .is_err()
        {
            shared.mark_write_failed();
        }
    }

    // Always report, even after a write failure: the server loop keys the
    // end of the turn off this message, and must never wait forever.
    let _ = done_tx.send(TurnFinished {
        generation,
        turn: shared.turns(),
        stop_reason: cursor.last_stop,
        error,
    });
}

/// Mirror one agent event into the shared log and push it to stdout as an
/// `event` notification.
async fn emit_agent_event(
    writer: &Writer,
    shared: &SharedState,
    event: &AgentEvent,
    cursor: &mut EventCursor,
) -> Result<(), RpcServerError> {
    let last_stop = &mut cursor.last_stop;
    let turn = match event {
        AgentEvent::TurnEnd {
            message,
            tool_results,
        } => {
            let turn = shared.bump_turn();
            *last_stop = message.stop_reason;
            for result in tool_results {
                shared.record(
                    result.clone(),
                    crate::session_store::entry_from_message(result),
                );
            }
            turn
        }
        AgentEvent::UserMessage(message) => {
            shared.record(
                message.clone(),
                pi_protocol::SessionEntry::UserMessage(message.clone()),
            );
            shared.turns()
        }
        AgentEvent::MessageEnd { message } => {
            *last_stop = message.stop_reason;
            cursor.last_usage = message.usage;
            shared.add_usage(message.usage);
            shared.record(
                Message {
                    role: Role::Assistant,
                    content: message.content.clone(),
                    model: Some(message.model.clone()),
                },
                pi_protocol::SessionEntry::AssistantMessage(message.clone()),
            );
            shared.turns()
        }
        AgentEvent::CompactionEnd {
            result: Some(entry @ pi_protocol::SessionEntry::Compaction { .. }),
            ..
        } => {
            // A compaction landed mid-run (pre-request, overflow recovery or
            // threshold): the mirror takes the compacted history and the
            // entry reaches the session file, as the manual verb does.
            if let pi_protocol::SessionEntry::Compaction {
                summary,
                retained_tail,
                ..
            } = entry
            {
                *shared.messages.lock() =
                    crate::compaction::replace_with_compaction(retained_tail, summary);
            }
            shared.append_entry(entry.clone());
            let announce = AgentEvent::EntryAppended {
                entry: entry.clone(),
            };
            for payload in agent_event_to_json(&announce, shared.turns(), cursor.last_usage) {
                writer.write_notification("event", payload).await?;
            }
            shared.turns()
        }
        _ => shared.turns(),
    };

    for payload in agent_event_to_json(event, turn, cursor.last_usage) {
        writer.write_notification("event", payload).await?;
    }
    if matches!(event, AgentEvent::AgentSettled) {
        shared.set_settled(true);
    }
    Ok(())
}

/// Upstream's `Model` object (`packages/ai/src/types.ts`) for a model.
///
/// `pi_protocol::Model` carries only identity and limits; the rest
/// (`baseUrl`, `reasoning`, `input`, `cost`) comes from the built-in catalog
/// when it lists the model, and is the neutral value (`""`, `false`,
/// `["text"]`, zero cost) for a custom one.
fn model_to_wire(model: &Model) -> Value {
    let spec = pi_ai::providers::find_provider(&model.provider.0);
    let entry = spec.and_then(|spec| spec.models.iter().find(|entry| entry.id == model.id));
    let base_url = spec
        .map(|spec| spec.base_url_for_api(model.api))
        .unwrap_or("");
    let mut input = vec!["text"];
    if entry.and_then(|entry| entry.input_image).unwrap_or(false) {
        input.push("image");
    }
    let per_million = |micro: Option<u64>| micro.unwrap_or(0) as f64 / 1_000_000.0;
    let pricing = entry.and_then(|entry| entry.pricing);
    json!({
        "id": model.id,
        "name": model.label.clone().unwrap_or_else(|| model.id.clone()),
        "api": model.api.api_id(),
        "provider": model.provider.0,
        "baseUrl": base_url,
        "reasoning": entry.and_then(|entry| entry.reasoning).unwrap_or(false),
        "input": input,
        "cost": {
            "input": per_million(pricing.map(|p| p.input_micro_usd)),
            "output": per_million(pricing.map(|p| p.output_micro_usd)),
            "cacheRead": per_million(pricing.map(|p| p.cache_read_micro_usd)),
            "cacheWrite": per_million(pricing.map(|p| p.cache_write_micro_usd)),
        },
        "contextWindow": model.context_window,
        "maxTokens": model.max_output_tokens,
    })
}

/// `SessionManager.getTree()`: the entries as a forest.
///
/// An entry whose parent is `null`, itself, or not in `entries` is a root.
/// Siblings are ordered by timestamp, oldest first. Built without recursion
/// so a very long session cannot overflow the stack.
fn build_session_tree(entries: &[Value]) -> Vec<Value> {
    let ids: Vec<Option<&str>> = entries
        .iter()
        .map(|entry| entry.get("id").and_then(Value::as_str))
        .collect();
    let index_of: std::collections::HashMap<&str, usize> = ids
        .iter()
        .enumerate()
        .filter_map(|(index, id)| id.map(|id| (id, index)))
        .collect();
    let mut labels: std::collections::HashMap<&str, (Option<&str>, Option<&str>)> =
        std::collections::HashMap::new();
    for entry in entries {
        if entry.get("type").and_then(Value::as_str) != Some("label") {
            continue;
        }
        let Some(target) = entry.get("targetId").and_then(Value::as_str) else {
            continue;
        };
        match entry.get("label").and_then(Value::as_str) {
            Some(label) if !label.is_empty() => {
                labels.insert(
                    target,
                    (Some(label), entry.get("timestamp").and_then(Value::as_str)),
                );
            }
            _ => {
                labels.remove(target);
            }
        }
    }
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); entries.len()];
    let mut roots: Vec<usize> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let parent = entry
            .get("parentId")
            .and_then(Value::as_str)
            .filter(|parent| Some(*parent) != ids[index])
            .and_then(|parent| index_of.get(parent).copied());
        match parent {
            Some(parent) => children[parent].push(index),
            None => roots.push(index),
        }
    }
    let timestamp = |index: usize| {
        entries[index]
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|stamp| chrono::DateTime::parse_from_rfc3339(stamp).ok())
            .map(|stamp| stamp.timestamp_millis())
            .unwrap_or(0)
    };
    for list in children.iter_mut() {
        list.sort_by_key(|index| timestamp(*index));
    }
    // Post-order: a node is built after all of its children.
    let mut order: Vec<usize> = Vec::with_capacity(entries.len());
    let mut stack: Vec<usize> = roots.clone();
    while let Some(index) = stack.pop() {
        order.push(index);
        stack.extend(children[index].iter().copied());
    }
    let mut built: Vec<Option<Value>> = vec![None; entries.len()];
    for &index in order.iter().rev() {
        let kids: Vec<Value> = children[index]
            .iter()
            .filter_map(|child| built[*child].take())
            .collect();
        let mut node = json!({ "entry": entries[index], "children": kids });
        if let Some((Some(label), stamp)) = ids[index].and_then(|id| labels.get(id)) {
            node["label"] = json!(label);
            if let Some(stamp) = stamp {
                node["labelTimestamp"] = json!(stamp);
            }
        }
        built[index] = Some(node);
    }
    roots
        .into_iter()
        .filter_map(|index| built[index].take())
        .collect()
}

/// What the event pump remembers between events.
///
/// `last_stop` answers the `prompt` response; `last_usage` is reported at
/// the top level of every `message_update`, matching upstream's stream,
/// where a provider that only reports usage at completion leaves it zero
/// until the first `message_end`.
#[derive(Debug)]
struct EventCursor {
    last_stop: StopReason,
    last_usage: pi_protocol::Usage,
}

impl Default for EventCursor {
    fn default() -> Self {
        Self {
            last_stop: StopReason::Empty,
            last_usage: pi_protocol::Usage::default(),
        }
    }
}

/// Write extension UI requests / errors produced by [`RpcExtensionUi`].
///
/// Upstream emits them bare (`{"type":"extension_ui_request",…}`); the
/// JSON-RPC dialect carries the same object as the params of a notification
/// named after its `type`.
async fn forward_extension_lines(writer: Writer, mut lines: mpsc::UnboundedReceiver<Value>) {
    while let Some(line) = lines.recv().await {
        let written = match writer.dialect {
            Dialect::Upstream => writer.write_value(&line).await,
            Dialect::JsonRpc => {
                let method = line
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("extension_ui_request")
                    .to_string();
                writer
                    .write_value(&json!({
                        "jsonrpc": JSONRPC_VERSION,
                        "method": method,
                        "params": line,
                    }))
                    .await
            }
        };
        if written.is_err() {
            break;
        }
    }
}

// ---------------------------------------------------------------------------
// Params
// ---------------------------------------------------------------------------

/// `prompt` params. The issue's canonical key is `text`; `message` is
/// accepted as an alias for parity with the upstream TypeScript RPC
/// command shape.
#[derive(Debug, Deserialize)]
struct PromptParams {
    #[serde(alias = "message")]
    text: String,
}

/// `setModel` params. Accepts either `{ "model": "provider/id" | "id" }`
/// or the upstream `{ "provider", "modelId" }` pair.
#[derive(Debug, Deserialize)]
struct SetModelParams {
    #[serde(default)]
    model: Option<String>,
    #[serde(default, alias = "providerId")]
    provider: Option<String>,
    #[serde(default, rename = "modelId")]
    model_id: Option<String>,
}

impl SetModelParams {
    /// Human-readable rendering used in error messages.
    fn describe(&self) -> String {
        if let Some(model) = self.model.as_deref() {
            model.to_string()
        } else {
            format!(
                "{}/{}",
                self.provider.as_deref().unwrap_or("?"),
                self.model_id.as_deref().unwrap_or("?")
            )
        }
    }
}

/// Resolve a model reference against the catalog.
fn resolve_model(models: &Models, params: &SetModelParams) -> Option<Model> {
    if let Some(raw) = params.model.as_deref() {
        if let Some((provider, id)) = raw.split_once('/') {
            return models.get_model(&ProviderId::new(provider), id).cloned();
        }
        return models
            .iter()
            .find(|(_, model)| model.id == raw)
            .map(|(_, model)| model.clone());
    }

    match (params.provider.as_deref(), params.model_id.as_deref()) {
        (Some(provider), Some(model_id)) => models
            .get_model(&ProviderId::new(provider), model_id)
            .cloned(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_agent_core::AgentError;
    use pi_protocol::Api;
    use serde_json::json;

    fn fake_model(provider: &str, id: &str) -> Model {
        Model {
            provider: ProviderId::new(provider),
            id: id.into(),
            api: Api::Faux,
            label: None,
            context_window: 8192,
            max_output_tokens: 1024,
        }
    }

    fn catalog() -> Models {
        let mut models = Models::new();
        models.set_provider(
            ProviderId::new("faux"),
            vec![fake_model("faux", "faux-model")],
        );
        models.set_provider(
            ProviderId::new("anthropic"),
            vec![fake_model("anthropic", "claude-sonnet-4-5")],
        );
        models
    }

    #[test]
    fn resolves_provider_qualified_model_ids() {
        let params: SetModelParams =
            serde_json::from_value(json!({"model": "anthropic/claude-sonnet-4-5"})).unwrap();
        let model = resolve_model(&catalog(), &params).expect("resolved");
        assert_eq!(model.provider, ProviderId::new("anthropic"));
        assert_eq!(model.id, "claude-sonnet-4-5");
    }

    #[test]
    fn resolves_bare_model_ids() {
        let params: SetModelParams =
            serde_json::from_value(json!({"model": "faux-model"})).unwrap();
        assert!(resolve_model(&catalog(), &params).is_some());
    }

    #[test]
    fn resolves_upstream_provider_model_id_pair() {
        let params: SetModelParams = serde_json::from_value(
            json!({"provider": "anthropic", "modelId": "claude-sonnet-4-5"}),
        )
        .unwrap();
        assert!(resolve_model(&catalog(), &params).is_some());
    }

    #[test]
    fn unknown_models_do_not_resolve() {
        let params: SetModelParams = serde_json::from_value(json!({"model": "nope/nope"})).unwrap();
        assert!(resolve_model(&catalog(), &params).is_none());
    }

    #[test]
    fn prompt_params_accept_text_and_message_aliases() {
        let from_text: PromptParams = serde_json::from_value(json!({"text": "hi"})).unwrap();
        assert_eq!(from_text.text, "hi");
        let from_message: PromptParams = serde_json::from_value(json!({"message": "hi"})).unwrap();
        assert_eq!(from_message.text, "hi");
    }

    #[tokio::test]
    async fn abort_without_a_turn_is_idempotent() {
        // No runtime stdin/stdout is touched: `handle_abort` only writes
        // when `expects_response` is true (it is false here).
        let (done_tx, _done_rx) = mpsc::unbounded_channel();
        let mut server = Server::with_dialect(
            RpcServerOptions {
                model: fake_model("faux", "faux-model"),
                models: catalog(),
                stream_fn: pi_ai::stream::SharedStreamFn::from(std::sync::Arc::new(
                    pi_ai::providers::faux::FauxProvider::default(),
                )
                    as std::sync::Arc<dyn pi_ai::stream::StreamFn>),
                system_prompt: String::new(),
                session_id: "session-test".into(),
                prompt_templates: Vec::new(),
                tool_executor: crate::tool_executor::default_executor(),
                thinking_level: None,
                permission_mode: crate::tool_permission::PermissionMode::Yolo,
                session_dir: None,
                storage: StorageKind::Jsonl,
                cwd: "/repo".into(),
                system_prompt_for_export: None,
                session_environment: Default::default(),
                tool_definitions: Vec::new(),
                extensions: Arc::new(ExtensionRuntime::empty()),
                extension_ui: None,
                skills: Vec::new(),
                router: None,
            },
            done_tx,
            Dialect::JsonRpc,
        );
        server
            .handle_abort(false, None)
            .await
            .expect("idempotent abort");
        assert!(server.current.is_none());
    }

    #[test]
    fn agent_errors_map_to_internal_error() {
        let err: AgentError = AgentError::Stream("boom".into());
        let mapped = JsonRpcError::internal(err.to_string());
        assert_eq!(mapped.code, super::super::error::codes::INTERNAL_ERROR);
    }
}
