//! Print (single-shot) mode driver — Stage 8 of the Rust port.
//!
//! [`run_print_mode`] owns the stdout stream for a single `pi --print`
//! invocation. It builds an [`Agent`], subscribes to its event
//! surface, runs the prompt, and emits the result in the format the
//! caller requested:
//!
//! - [`OutputFormat::Text`] streams text deltas as they arrive and
//!   ends with the final assistant text. Designed for `cat prompt.txt
//!   | pi --print` style scripts.
//! - [`OutputFormat::Json`] collects every event and prints one final
//!   JSON object on stdout at the end of the turn. Errors are wrapped
//!   in `{ "error": { "type": …, "message": … } }` so downstream
//!   parsers can rely on a single JSON document.
//! - [`OutputFormat::JsonEvents`] streams one NDJSON object per
//!   [`AgentEvent`]. Each line is flushed immediately so a pipe
//!   consumer does not lose data on a crash. The wire shape mirrors
//!   the `pi-coding-agent` RPC surface so the same consumer code can
//!   read either feed.
//!
//! Signal handling is intentionally minimal: the driver installs
//! `tokio::signal` listeners for `SIGINT` / `SIGTERM` that flip an
//! atomic flag and (for SIGINT) escalate to a hard exit on the second
//! press. We do not bring in `signal-hook` — the issue explicitly
//! calls this out.
//!
//! Session integration is opt-in: when the caller passes a
//! [`PrintModeOptions::session`] or sets it to `Some(None)` for
//! `--continue` we attach to the matching
//! [`SessionWriter`](pi_session::SessionWriter) — the same Stage 5
//! SQLite store the TUI's `/resume` reads. Otherwise we open a fresh
//! database under `--session-dir` and write a header + user/assistant
//! rows as the turn progresses. The writer is checkpointed on the way
//! out so the next `--continue` invocation sees a consistent file.
//!
//! Legacy Stage 4 JSONL sessions found in `--session-dir` are migrated
//! into SQLite in place (best-effort, source preserved) before the
//! writer opens, and a resumed session replays its stored user /
//! assistant messages into the agent context.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use clap::ValueEnum;
use futures::FutureExt;
use pi_agent_core::tools::ToolExecutor;
use pi_agent_core::{Agent, AgentError, AgentEvent, AgentOptions, RetryPolicy, ThinkingLevel};
use pi_ai::stream::SharedStreamFn;
use pi_protocol::{
    AssistantMessage, Content, ImageContent, Message, Model, Role, StopReason, Usage,
};
use pi_session::{SessionEntry, SessionReader, SessionWriter};
use pi_tui::app::TurnState;
use serde::{Deserialize, Serialize};
use serde_json::json;
use thiserror::Error;
use tokio::io::{AsyncWriteExt, Stdout};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::agent_session::compaction::CompactionEnv;
use crate::agent_session::extension_events::spawn_extension_event_pump;
use crate::agent_session::run::{run_prompt, RunConfig};
use crate::extensions::lifecycle::ExtensionLifecycleHooks;
use crate::extensions::wiring::ExtensionRuntime;
use crate::file_processor::FileError;
use crate::session_store::jsonl;
use crate::session_store::{
    iso_timestamp_now, kind_of, session_file_name, SessionHeader, StorageKind,
};
use crate::tool_executor::{default_executor, SessionEnvironmentSlot};
use crate::tool_permission::{PermissionGate, PermissionMode};
use pi_extensions::session_state::{SessionSnapshot, SessionStateHost};

/// Maximum size (in bytes) for any single stdout write. Keeps the
/// pipe buffer from blocking the agent thread.
const WRITE_CHUNK: usize = 16 * 1024;

/// Output formats for print mode.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputFormat {
    /// Stream the final reply text on stdout (default).
    #[default]
    Text,
    /// Emit one JSON object at the end of the turn.
    Json,
    /// Stream NDJSON events on stdout (one JSON object per line).
    JsonEvents,
}

impl std::fmt::Display for OutputFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            OutputFormat::Text => "text",
            OutputFormat::Json => "json",
            OutputFormat::JsonEvents => "json-events",
        };
        f.write_str(s)
    }
}

/// Errors that abort print mode.
///
/// Each variant maps to a sysexits-style exit code via
/// [`PrintModeError::exit_code`] so `main` can return it without
/// duplicating the table.
#[derive(Debug, Error)]
pub enum PrintModeError {
    /// `@file` expansion failed.
    #[error(transparent)]
    File(#[from] FileError),
    /// Failed to build the agent (missing model, bad stream fn, …).
    #[error("agent setup failed: {0}")]
    AgentSetup(String),
    /// Agent turn raised a stream / tool / provider error.
    #[error("agent error: {0}")]
    Agent(String),
    /// User interrupted with `Ctrl+C` (exit code 130).
    #[error("interrupted")]
    Interrupted,
    /// User sent `SIGTERM` (exit code 143).
    #[error("terminated")]
    Terminated,
    /// `--max-turns` was exceeded (exit code 1).
    #[error("max turns exceeded ({max})")]
    MaxTurnsExceeded {
        /// Limit that was hit.
        max: u32,
    },
    /// Failed to open / write the session log.
    #[error("session log: {0}")]
    Session(String),
    /// stdout I/O failure.
    #[error("stdout: {0}")]
    Stdout(#[from] std::io::Error),
}

impl PrintModeError {
    /// Process exit code for this error.
    ///
    /// Ordinary failures are flattened to `1` like upstream pi; set
    /// `PI_LEGACY_SYSEXITS=1` to get the old sysexits codes back (see
    /// [`crate::exit_codes`]). `Interrupted` / `Terminated` keep
    /// `128 + signal`, which both implementations use.
    pub fn exit_code(&self) -> u8 {
        use crate::exit_codes;
        match self {
            PrintModeError::File(inner) => inner.exit_code(),
            PrintModeError::AgentSetup(_) => exit_codes::flatten(78),
            PrintModeError::Agent(_) => exit_codes::flatten(70),
            PrintModeError::Interrupted => exit_codes::SIGINT,
            PrintModeError::Terminated => exit_codes::SIGTERM,
            PrintModeError::MaxTurnsExceeded { .. } => exit_codes::FAILURE,
            PrintModeError::Session(_) => exit_codes::flatten(70),
            PrintModeError::Stdout(_) => exit_codes::flatten(74),
        }
    }
}

/// Final outcome of a print-mode invocation.
///
/// Returned alongside the [`ExitCode`] so callers (notably the
/// integration tests) can assert on the structured shape.
#[derive(Debug, Clone)]
pub struct PrintModeResult {
    /// Final assistant message produced by the agent.
    pub final_message: Option<AssistantMessage>,
    /// Token usage reported by the agent.
    pub usage: Usage,
    /// Stop reason the agent returned.
    pub stop_reason: StopReason,
    /// Number of turns actually executed (1 for a normal single-shot
    /// prompt; > 1 when the loop iterated through tool calls).
    pub turns: u32,
    /// Path of the session database the agent wrote to (when session
    /// logging was enabled).
    pub session_path: Option<PathBuf>,
    /// The final response ended in `error`, `aborted` or `length` and the
    /// output format is `text`, upstream's rule for exiting 1
    /// (`print-mode.ts:145`).
    pub failed_response: bool,
}

impl PrintModeResult {
    /// Process exit code for a run that otherwise finished.
    pub fn exit_code(&self) -> u8 {
        if self.failed_response {
            crate::exit_codes::FAILURE
        } else {
            0
        }
    }
}

/// The session-state bridge for `pi --print`.
///
/// Print mode has no frame loop, no entry tree and no prompt queue, so
/// this answers what a one-shot turn can answer truthfully: the
/// cancellation barrier ([`SessionStateHost::abort`]), an always-empty
/// queue ([`SessionStateHost::has_pending_messages`]), the wait a
/// command handler parks on ([`SessionStateHost::wait_for_idle`]), the
/// read-only view the run publishes ([`Self::publish`]: tools, model,
/// thinking level, system-prompt options) and the session lifecycle
/// ([`SessionStateHost::session_action`]): `reload` succeeds, and the
/// operations that would replace the one session reject with a reason.
///
/// Mutations (`setActiveTools`, `setModel`, ...) keep the trait's "not
/// available here" defaults.
pub struct PrintSessionState {
    turn: Arc<TurnState>,
    /// What the run publishes about itself once the session is resolved
    /// (`pi.getActiveTools()`, `ctx.model`, `ctx.getSystemPromptOptions()`,
    /// ...). `None` until [`Self::publish`] runs, which keeps the old empty
    /// view for an embedder that never publishes.
    snapshot: parking_lot::Mutex<Option<SessionSnapshot>>,
    /// Session metadata the built-in tools read; shared with the executor
    /// the extension load builds and filled by the driver once it knows the
    /// session and model.
    environment: SessionEnvironmentSlot,
}

impl PrintSessionState {
    /// Wrap a fresh turn flag, shared by the extension host and the driver.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            turn: Arc::new(TurnState::new()),
            snapshot: parking_lot::Mutex::new(None),
            environment: SessionEnvironmentSlot::default(),
        })
    }

    /// Publish the run's own view of the session for the extension getters.
    pub fn publish(&self, snapshot: SessionSnapshot) {
        *self.snapshot.lock() = Some(snapshot);
    }

    /// The slot behind the tools' `PI_*` session variables.
    pub fn environment(&self) -> SessionEnvironmentSlot {
        self.environment.clone()
    }

    /// The flag the driver publishes each turn to.
    pub fn turn(&self) -> &TurnState {
        &self.turn
    }

    /// A clone of the shared flag, for a caller that moves it into a task.
    pub fn turn_handle(&self) -> Arc<TurnState> {
        self.turn.clone()
    }
}

impl std::fmt::Debug for PrintSessionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrintSessionState").finish_non_exhaustive()
    }
}

#[async_trait::async_trait]
impl SessionStateHost for PrintSessionState {
    fn snapshot(&self) -> Option<SessionSnapshot> {
        // `None` (before the run publishes, or for an embedder that never
        // does) is what the empty view renders as, so a print-mode
        // `pi.getActiveTools()` keeps answering the same all-false record
        // the unwired host gave it.
        self.snapshot.lock().clone()
    }

    fn abort(&self) -> Result<(), String> {
        // Cancel in place, for the same reason the TUI bridge does: a
        // `context` handler's abort has to stop the provider call that
        // handler precedes, and a throw from that same handler does not.
        self.turn.fire();
        // `fire` reporting "no turn to cancel" is not a failure. Upstream's
        // `ctx.abort()` has no return value, so a host that is wired but
        // idle still owes the extension a resolved call.
        Ok(())
    }

    fn has_pending_messages(&self) -> bool {
        // One prompt per invocation, and it is in flight or done — never
        // queued behind anything.
        false
    }

    async fn wait_for_idle(&self) -> Result<(), String> {
        // Resolves at once for the command path: `run_extension_command`
        // returns before the agent is built, so no turn has begun and the
        // flag reads clear. A handler that reaches this during a turn waits
        // for that turn's own `end`.
        self.turn.wait_until_idle().await;
        Ok(())
    }

    async fn session_action(
        &self,
        op: &str,
        _payload: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        // Print mode runs one prompt against one session and exits, so there
        // is no second session to switch to and no loop to hand a
        // replacement to. The reason is spelled out because the extension
        // sees it as the rejection text.
        match op {
            "newSession" | "switchSession" | "fork" | "navigateTree" => Err(format!(
                "ctx.{op}() is not available in print mode: a print run is one prompt \
                 against one session file and cannot replace it. Use interactive or RPC mode."
            )),
            "compact" => Err(
                "ctx.compact() is not available in print mode: compaction needs the \
                 interactive session loop."
                    .to_string(),
            ),
            // Extensions and resources are read once at startup and the
            // process exits after the prompt, so a reload has nothing to
            // refresh that anyone could observe afterwards.
            "reload" => Ok(serde_json::json!({ "cancelled": false })),
            other => Err(format!("ctx.{other}() is not a session action")),
        }
    }
}

/// What `pi.getActiveTools()`, `ctx.model` and `ctx.getSystemPromptOptions()`
/// answer in a print run. The tool list mirrors the interactive loop's: the
/// extension host's registrations for `getAllTools()`, the executor's
/// advertised names for the active set.
fn print_session_snapshot(
    options: &PrintModeOptions,
    session: Option<&SessionHandle>,
) -> SessionSnapshot {
    use crate::extensions::session_bridge::{derived_prompt_options, model_info, session_info};
    let (all_tools, commands) = match options.extensions.host() {
        Some(host) => (
            host.registered_tool_infos(),
            host.registered_command_infos(),
        ),
        None => (Vec::new(), Vec::new()),
    };
    let cwd = std::env::current_dir()
        .ok()
        .map(|path| path.display().to_string());
    let mut snapshot = SessionSnapshot {
        active_tools: options
            .tool_executor
            .definitions()
            .into_iter()
            .map(|definition| definition.name)
            .collect(),
        all_tools,
        commands,
        session_name: options.session_name.clone(),
        thinking_level: options
            .thinking_level
            .map(|level| level.as_str())
            .unwrap_or("off")
            .to_string(),
        model: Some(model_info(&options.model)),
        session: session.map(|handle| {
            session_info(
                &handle.session_id,
                Some(handle.path.as_path()),
                options.session_name.as_deref(),
                cwd.as_deref(),
            )
        }),
        ..SessionSnapshot::default()
    };
    snapshot.system_prompt_options = Some(derived_prompt_options(&snapshot));
    snapshot
}

/// Inputs for [`run_print_mode`].
#[derive(Clone)]
pub struct PrintModeOptions {
    /// The prompt text the user supplied (already `@file` + stdin
    /// expanded).
    pub prompt: String,
    /// Model to drive the agent.
    pub model: Model,
    /// Streaming implementation (typically the faux provider in tests,
    /// the OpenAI / Anthropic adapter in production).
    pub stream_fn: SharedStreamFn,
    /// System prompt prepended to the turn.
    pub system_prompt: String,
    /// Optional session to attach to. `Some(Some(path))` means
    /// `--session <path>` was passed; `Some(None)` means `--continue`
    /// (most-recent); `None` means start fresh.
    pub session: Option<Option<String>>,
    /// Directory under which new session files are created. Defaults to
    /// `~/.pi/agent/sessions/--<encoded-cwd>--`, upstream's layout.
    pub session_dir: PathBuf,
    /// Which backend records the transcript. `jsonl` (the default) writes
    /// upstream's `<ISO>_<uuid>.jsonl`; `sqlite` writes the `pi-session`
    /// database the interactive TUI uses.
    pub storage: StorageKind,
    /// Hard turn cap (`0` = unlimited).
    pub max_turns: u32,
    /// Output format.
    pub output_format: OutputFormat,
    /// Tool executor the agent loop dispatches model tool calls to.
    /// The `pi` binary passes [`default_executor`]; passing a custom
    /// executor lets tests script tool traffic.
    pub tool_executor: Arc<dyn ToolExecutor>,
    /// Loaded JS extensions. When a prompt is `/name args` and `name`
    /// is an extension command (`pi.registerCommand`), print mode runs
    /// the JS handler instead of calling the model, and persists the
    /// handler's `pi.appendEntry` / `pi.sendMessage` side effects into
    /// the session.
    pub extensions: Arc<ExtensionRuntime>,
    /// Agent-level retry budget for the assistant call, resolved from
    /// `settings.json` by the caller (`config::load_agent_retry_policy`).
    pub retry: RetryPolicy,
    /// Thinking level for this run, or `None` to leave the agent's own
    /// default alone.
    ///
    /// The binary resolves it from `--thinking` / the saved
    /// `modelThinkingLevels["provider/modelId"]` entry /
    /// `defaultThinkingLevel`; tests leave it `None` so a run stays
    /// byte-identical to before this existed.
    pub thinking_level: Option<ThinkingLevel>,
    /// The session-state bridge injected into the extension host at load
    /// time. The driver publishes each turn's token and flag here, which is
    /// what makes `ctx.abort()` cancel the turn this run is about to make.
    pub session_state: Arc<PrintSessionState>,
    /// Optional display name for the session (`--name <text>`). Persisted
    /// with the session, so a later `--resume` shows the same name the TUI
    /// would.
    pub session_name: Option<String>,
    /// Tool-call permission mode for this run.
    ///
    /// Print mode has no render loop, so the gate it installs has no bridge
    /// and a gated call is refused with an explanation instead of a prompt.
    /// `--yolo` (or `permission: "yolo"`) is what lets a headless run touch
    /// the filesystem.
    pub permission_mode: PermissionMode,
}

impl PrintModeOptions {
    /// Convenience constructor for the common case (text output, fresh
    /// session, no max-turns cap). Tests use this to avoid repeating
    /// the boilerplate.
    pub fn text(prompt: impl Into<String>, model: Model, stream_fn: SharedStreamFn) -> Self {
        Self {
            prompt: prompt.into(),
            model,
            stream_fn,
            system_prompt: String::new(),
            session: None,
            session_dir: default_session_dir(),
            storage: StorageKind::default(),
            permission_mode: PermissionMode::Default,
            max_turns: 0,
            output_format: OutputFormat::Text,
            tool_executor: default_executor(),
            extensions: Arc::new(ExtensionRuntime::empty()),
            retry: RetryPolicy::default(),
            thinking_level: None,
            session_state: PrintSessionState::new(),
            session_name: None,
        }
    }
}

/// What print mode sends besides [`PrintModeOptions::prompt`]: the
/// `@file` images attached to the first prompt and the remaining positional
/// messages, sent one after another (upstream `runPrintMode`'s
/// `initialImages` / `messages`).
#[derive(Debug, Clone, Default)]
pub struct PrintInputs {
    /// Images attached to the first prompt.
    pub images: Vec<ImageContent>,
    /// Prompts sent sequentially after the first one completes.
    pub follow_ups: Vec<String>,
}

/// Run a single print-mode invocation.
///
/// This is the entry point both `main.rs` and the integration tests
/// use. The function builds an [`Agent`], wires signal handlers,
/// subscribes to events, and writes to stdout according to
/// `options.output_format`. It does not call `std::process::exit` —
/// the caller maps the returned [`Result`] to an exit code so the
/// function remains unit-testable.
pub async fn run_print_mode(options: PrintModeOptions) -> Result<PrintModeResult, PrintModeError> {
    run_print_mode_with(options, PrintInputs::default()).await
}

/// [`run_print_mode`] with `@file` images and follow-up messages.
pub async fn run_print_mode_with(
    options: PrintModeOptions,
    inputs: PrintInputs,
) -> Result<PrintModeResult, PrintModeError> {
    if options.prompt.trim().is_empty() && inputs.images.is_empty() {
        return Err(PrintModeError::AgentSetup(
            "prompt is empty after file/stdin expansion".into(),
        ));
    }

    let signal_state = Arc::new(SignalState::default());
    install_signal_handlers(signal_state.clone())?;

    // Resolve session target (if any) before constructing the agent so
    // we can fail fast on a missing / corrupt database.
    // The session layer announces `entry_appended` / `session_info_changed`
    // on its own channel; the loop below drains it through the same emitter
    // as the agent's events so both land on stdout in emission order.
    let (session_events, mut session_event_rx) = tokio::sync::mpsc::unbounded_channel();
    // Held for the whole run so the receiver cannot close under the select
    // loop: a closed channel makes `recv()` return `None` immediately and
    // forever, which would spin the loop hot. Dropping the last handle mid
    // run is the only way it could close, and that cannot happen while this
    // binding is alive.
    let _session_events_keepalive = session_events.clone();
    let mut session_writer =
        resolve_session(&options, &inputs.images, Some(session_events.clone()))?;
    let session_path = session_writer.as_ref().map(|s| s.path.clone());

    options
        .session_state
        .publish(print_session_snapshot(&options, session_writer.as_ref()));

    // `/name args` may name an extension command (`pi.registerCommand`).
    // Those run inside the extension host only — no model request is
    // made and the turn counter stays at 0.
    if let Some((name, args)) = extension_command_invocation(&options.prompt) {
        if options.extensions.has_command(&name) {
            return run_extension_command(&options, &name, args, session_writer, session_path)
                .await;
        }
    }

    let agent = Arc::new(AsyncMutex::new(build_agent(&options)?));
    // Extension events that fire inside a run (`before_agent_start`,
    // `context`, the provider boundary) ride the async lifecycle seam, since
    // the synchronous fan-out cannot await a plugin's answer. Print mode does
    // not install the agent-event pump, so this is the only place those events
    // reach extensions here.
    {
        let hooks = Arc::new(ExtensionLifecycleHooks::new(options.extensions.clone()));
        agent.lock().await.hooks_mut().lifecycle = Some(hooks);
    }
    // The agent-event half of the extension surface (`agent_start`,
    // `turn_end`, `message_*`, `tool_execution_*`, ...), the same pump the
    // TUI and RPC modes run.
    let extension_pump = if options.extensions.has_any_subscriber() {
        let events = agent.lock().await.subscribe();
        Some(spawn_extension_event_pump(
            options.extensions.clone(),
            None,
            events,
        ))
    } else {
        None
    };
    // Replay the stored conversation so `--continue` / `--session <id>`
    // resumes with the same context the TUI would load.
    if let Some(handle) = session_writer.as_ref().filter(|h| !h.history.is_empty()) {
        let mut guard = agent.lock().await;
        guard.state_mut().messages.extend(handle.history.clone());
    }
    // Tools read the session / model / thinking level from this slot (the
    // `PI_*` shell variables, the non-vision image note). An ephemeral run
    // has no session file but still gets an id, like upstream's in-memory
    // session.
    {
        let ephemeral_id;
        let session_id = match session_writer.as_ref() {
            Some(handle) => handle.session_id.as_str(),
            None => {
                ephemeral_id = new_session_id();
                ephemeral_id.as_str()
            }
        };
        crate::session_env::refresh_from_agent(
            &options.session_state.environment,
            session_id,
            session_path.as_deref(),
            &*agent.lock().await,
        );
    }
    let mut subscriber = agent.lock().await.subscribe();

    // Kick off the prompt in the background. Cancellation in this
    // stage is cooperative — when SIGINT arrives we mark the
    // `interrupted` flag and continue draining events until the agent
    // surfaces a `TurnEnd` (the faux provider honours the flag
    // immediately; production providers run to completion or
    // `stop_reason = Aborted`).
    //
    // The same pair the TUI's `App::submit` publishes: a token
    // `ctx.abort()` fires and a busy flag `ctx.waitForIdle()` watches.
    // Both are stored *before* the prompt starts, because the handlers
    // that read them — `input`, then `context` — run inside it.
    let turn = options.session_state.turn_handle();
    let cancel = CancellationToken::new();
    turn.begin(cancel.clone());
    let prompt_handle = {
        // The first prompt carries the `@file` images; the follow-ups are
        // sent one after another, each as its own turn (upstream
        // `session.prompt` in a loop).
        let mut prompts = vec![(options.prompt.clone(), inputs.images.clone())];
        prompts.extend(
            inputs
                .follow_ups
                .iter()
                .map(|message| (message.clone(), Vec::new())),
        );
        let agent = agent.clone();
        let signal_state = signal_state.clone();
        let extensions = options.extensions.clone();
        // Auto-compaction, overflow recovery and queue continuation are
        // shared with RPC (`agent_session::run`).
        let run_config = RunConfig {
            env: CompactionEnv {
                extensions: Some(options.extensions.clone()),
                stream_fn: options.stream_fn.clone(),
                retry: Some(options.retry),
            },
            settings: crate::config::load_compaction_settings_default(),
        };
        tokio::spawn(async move {
            let mut guard = agent.lock().await;
            // Installed before the first extension handler runs, so an
            // abort from that handler cancels the request it precedes.
            guard.set_cancellation_token(cancel.clone());
            let mut result = Ok(());
            for (prompt, images) in prompts {
                if cancel.is_cancelled()
                    || signal_state
                        .interrupted
                        .load(std::sync::atomic::Ordering::SeqCst)
                {
                    break;
                }
                // `pi -p` is upstream's `session.prompt(...)` too, so the
                // `input` chain runs here exactly as it does in the TUI: a
                // handler that rewrites the prompt rewrites the one-shot
                // request, and one that claims it produces no request at all
                // (`agent-session.ts:1195`).
                let (prompt, images) = match crate::extensions::input_event::dispatch(
                    &extensions,
                    &prompt,
                    images,
                    None,
                )
                .await
                {
                    crate::extensions::input_event::InputEventOutcome::Continue {
                        text,
                        images,
                    } => (text, images),
                    crate::extensions::input_event::InputEventOutcome::Block { .. } => {
                        debug!("input was claimed by an extension; sending nothing");
                        continue;
                    }
                };
                let mut content = vec![Content::text(prompt)];
                content.extend(images.into_iter().map(Content::Image));
                result = run_prompt(&mut guard, &run_config, content).await;
                if result.is_err() {
                    break;
                }
            }
            drop(guard);
            // One write for both halves: the flag `ctx.waitForIdle()`
            // watches, and the token slot `ctx.abort()` fires. Splitting
            // them would leave a window in which the turn reads as finished
            // but still cancels.
            turn.end();
            if signal_state
                .interrupted
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                // Leave the inner error intact; the outer loop will
                // map it to the right exit code.
                debug!("prompt returned after interrupt signal");
            }
            result
        })
    };

    let mut stdout = tokio::io::stdout();
    let mut emitter = EventEmitter::new(options.output_format, options.max_turns);
    // Upstream opens an NDJSON stream with a `session` header line
    // (`packages/coding-agent/docs/json.md`), so a consumer can read the
    // session id and cwd before the first event arrives. A `--no-session`
    // run has no session to name, so it starts with the first event
    // instead of inventing an id that is never persisted.
    if options.output_format == OutputFormat::JsonEvents {
        if let Some(handle) = session_writer.as_ref() {
            let header = crate::rpc::events::session_header(
                &handle.session_id,
                &chrono::Utc::now().to_rfc3339(),
                &std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
            );
            emitter.emit_prepared(header, &mut stdout).await?;
        }
    }
    let mut tally = RunTally::new();
    let mut prompt_result: Result<(), AgentError> = Ok(());

    // Periodically check the signal flag so we react within a few
    // hundred milliseconds even when no event is flowing.
    let mut tick = tokio::time::interval(Duration::from_millis(150));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            biased;
            _ = tick.tick() => {
                if signal_state.terminate_now.load(Ordering::SeqCst) {
                    drain_session_events(&mut session_event_rx, &mut emitter, &mut stdout).await?;
                    emitter.flush(&mut stdout).await?;
                    return Err(PrintModeError::Interrupted);
                }
                if emitter.max_turns_exceeded() {
                    drain_session_events(&mut session_event_rx, &mut emitter, &mut stdout).await?;
                    emitter.flush(&mut stdout).await?;
                    return Err(PrintModeError::MaxTurnsExceeded {
                        max: options.max_turns,
                    });
                }
            }
            // Session-layer events (`entry_appended`, `session_info_changed`,
            // and later the compaction bracket) ride their own channel and
            // go through the same emitter, so a consumer reading stdout
            // sees one ordered stream rather than two interleaved ones.
            event = session_event_rx.recv() => {
                // Unreachable while `_session_events_keepalive` is alive.
                let Some(event) = event else { break };
                emitter.handle_event(event, &mut stdout).await?;
            }
            event = subscriber.recv() => {
                let Some(event) = event else {
                    // Sender closed — the prompt task finished.
                    break;
                };
                let kind = emitter.handle_event(event, &mut stdout).await?;
                if tally.apply(kind, session_writer.as_mut()) && emitter.max_turns_exceeded() {
                    drain_session_events(&mut session_event_rx, &mut emitter, &mut stdout).await?;
                    emitter.flush(&mut stdout).await?;
                    return Err(PrintModeError::MaxTurnsExceeded {
                        max: options.max_turns,
                    });
                }
            }
        }

        if prompt_handle.is_finished() {
            // Drain any remaining events the agent emitted between the
            // last `recv()` and the JoinHandle finishing.
            while let Ok(event) = subscriber.try_recv() {
                let kind = emitter.handle_event(event, &mut stdout).await?;
                tally.apply(kind, session_writer.as_mut());
            }
            break;
        }
    }

    match (&mut prompt_result, prompt_handle.now_or_never()) {
        (_, Some(Ok(Ok(())))) => {}
        (_, Some(Ok(Err(err)))) => {
            prompt_result = Err(map_agent_error(err));
        }
        (_, Some(Err(join_err))) => {
            prompt_result = Err(AgentError::Stream(format!(
                "prompt task panicked: {join_err}"
            )));
        }
        _ => {}
    }

    // Extensions may have appended entries / messages while handling
    // agent events during the turn; persist whatever is pending.
    persist_print_side_effects(session_writer.as_mut(), &options.extensions);
    if let Some(writer) = session_writer.as_mut() {
        writer.flush()?;
    }

    // The run is over but the channel may still hold entries written on the
    // last turn boundary.
    drain_session_events(&mut session_event_rx, &mut emitter, &mut stdout).await?;
    emitter.flush(&mut stdout).await?;

    if signal_state.interrupted.load(Ordering::SeqCst) {
        return Err(PrintModeError::Interrupted);
    }
    if signal_state.terminated.load(Ordering::SeqCst) {
        return Err(PrintModeError::Terminated);
    }

    // The agent is done; dropping it closes the event fan-out so the
    // extension pump delivers what is left and ends.
    drop(agent);
    if let Some(pump) = extension_pump {
        let _ = tokio::time::timeout(Duration::from_secs(5), pump).await;
    }

    if let Err(err) = prompt_result {
        // Surface the error on stderr; the structured JSON variant is
        // already on stdout via the emitter when the user asked for
        // `json` / `json-events`.
        match options.output_format {
            OutputFormat::Json => {
                let payload = json!({
                    "error": {
                        "type": "agent",
                        "message": err.to_string(),
                    }
                });
                crate::output_guard::write_raw_stdout(&format!("{payload}\n"))?;
            }
            _ => {
                eprintln!("pi: agent error: {err}");
            }
        }
        return Err(PrintModeError::Agent(err.to_string()));
    }

    // Upstream (`print-mode.ts:145`): in text mode a final response that
    // ended in `error`, `aborted` or `length` is reported on stderr and the
    // process exits 1.
    let failed_response = options.output_format == OutputFormat::Text
        && matches!(
            tally.stop_reason,
            StopReason::Error | StopReason::Aborted | StopReason::MaxTokens
        );
    if failed_response {
        match tally.stop_reason {
            StopReason::MaxTokens => {
                eprintln!("Response was truncated: the model reached its output token limit.")
            }
            reason => eprintln!(
                "{}",
                tally.error_message.clone().unwrap_or_else(|| format!(
                    "Request {}",
                    if reason == StopReason::Aborted {
                        "aborted"
                    } else {
                        "error"
                    }
                ))
            ),
        }
    }

    Ok(PrintModeResult {
        final_message: tally.last_message,
        usage: tally.usage,
        stop_reason: tally.stop_reason,
        turns: tally.turn_count,
        session_path,
        failed_response,
    })
}

/// What the run loop learns from the agent's events.
struct RunTally {
    last_message: Option<AssistantMessage>,
    usage: Usage,
    stop_reason: StopReason,
    /// Error text of the last response, for the stderr line.
    error_message: Option<String>,
    turn_count: u32,
    /// The first user message is persisted up front by `resolve_session`;
    /// later ones (follow-up messages) are persisted as the agent emits them.
    user_messages_seen: usize,
}

impl RunTally {
    fn new() -> Self {
        Self {
            last_message: None,
            usage: Usage::default(),
            stop_reason: StopReason::Empty,
            error_message: None,
            turn_count: 0,
            user_messages_seen: 0,
        }
    }

    /// Fold one event into the tally and the session file. Returns whether it
    /// closed a turn.
    fn apply(&mut self, kind: EventKind, writer: Option<&mut SessionHandle>) -> bool {
        match kind {
            EventKind::User(message) => {
                self.user_messages_seen += 1;
                if self.user_messages_seen > 1 {
                    if let Some(writer) = writer {
                        writer.append(SessionEntry::UserMessage(message));
                    }
                }
            }
            EventKind::Message(message) => {
                self.usage = message.usage;
                self.stop_reason = message.stop_reason;
                self.error_message = message.error_message.clone();
                self.last_message = Some(message);
            }
            EventKind::TurnBoundary(tool_results) => {
                self.turn_count += 1;
                record_turn(writer, self.last_message.take(), tool_results);
                return true;
            }
            // A compaction landed: the entry is what a resumed session
            // replays.
            EventKind::Compaction(entry) => {
                if let Some(writer) = writer {
                    writer.append(entry);
                }
            }
            EventKind::Quiet => {}
        }
        false
    }
}

// ---------------------------------------------------------------------------
// Event emitter
// ---------------------------------------------------------------------------

/// Persist one finished turn: the assistant message, then the tool results
/// that answer its tool calls, in the order upstream writes them. Without the
/// results a resumed session replays tool calls with no answer.
fn record_turn(
    writer: Option<&mut SessionHandle>,
    assistant: Option<AssistantMessage>,
    tool_results: Vec<Message>,
) {
    let Some(writer) = writer else {
        return;
    };
    if let Some(message) = assistant {
        writer.append_assistant(message);
    }
    for result in &tool_results {
        writer.append_tool_result(result);
    }
}

/// One event category the emitter reports back to [`run_print_mode`].
#[derive(Debug)]
enum EventKind {
    /// A user message entered the conversation.
    User(Message),
    /// A final assistant message is ready.
    Message(AssistantMessage),
    /// `TurnEnd` was emitted (used to bump the turn counter), carrying the
    /// tool results the turn produced so they reach the session file.
    TurnBoundary(Vec<Message>),
    /// A compaction finished and produced this session entry.
    Compaction(SessionEntry),
    /// Anything else — no work to do.
    Quiet,
}

/// Shared state between [`run_print_mode`] and the per-event
/// [`EventEmitter`]. Centralises the buffers so the emitter can flush
/// the right shape when the turn ends or the caller asks for it.
/// The reply text a `message_update` carries, or `None` for any other event.
///
/// Upstream's `--print` writes the assistant's reply. A reasoning model also
/// streams `thinking_delta` inside the *same* `assistantMessageEvent`
/// envelope, so matching on the shared `/assistantMessageEvent/delta` path
/// alone sent the model's chain of thought to stdout as well: against
/// `minimax-cn/MiniMax-M2.7`, `pi --print "Reply with exactly: PONG"` printed
/// `The user wants me to reply with exactly "PONG".PONG` while the reference
/// printed `PONG`.
fn reply_text_delta(payload: &serde_json::Value) -> Option<&str> {
    let inner = payload.get("assistantMessageEvent")?;
    if inner.get("type").and_then(|kind| kind.as_str()) != Some("text_delta") {
        return None;
    }
    inner.get("delta").and_then(|delta| delta.as_str())
}

struct EventEmitter {
    output_format: OutputFormat,
    /// Number of turns we have emitted so far. The cap is
    /// `max_turns`; when `count == max_turns` and a new
    /// `TurnEnd` arrives we surface [`EventKind::TurnBoundary`] and
    /// the caller exits with `MaxTurnsExceeded`.
    turn_count: u32,
    /// Latest cumulative usage the stream has seen, reported at the top
    /// level of every `message_update` (upstream's shape). Only updated on
    /// `MessageEnd`, so it stays zero for the deltas of the message that is
    /// still streaming — which is what upstream documents for a provider
    /// that reports usage at completion.
    last_usage: pi_protocol::Usage,
    max_turns: u32,
    /// Buffered text for `OutputFormat::Text` — we only flush when the
    /// turn ends so we can guarantee the final newline.
    text_buffer: String,
    /// Buffered events for `OutputFormat::Json` so we can wrap the
    /// whole turn in one final document.
    json_events: Vec<serde_json::Value>,
    /// Whether anything has been written to stdout yet (used to
    /// decide whether to prepend a leading newline in text mode).
    wrote_any: bool,
}

impl EventEmitter {
    fn new(output_format: OutputFormat, max_turns: u32) -> Self {
        Self {
            output_format,
            turn_count: 0,
            last_usage: pi_protocol::Usage::default(),
            max_turns,
            text_buffer: String::new(),
            json_events: Vec::new(),
            wrote_any: false,
        }
    }

    fn max_turns_exceeded(&self) -> bool {
        self.max_turns > 0 && self.turn_count >= self.max_turns
    }

    async fn handle_event(
        &mut self,
        event: AgentEvent,
        stdout: &mut Stdout,
    ) -> Result<EventKind, PrintModeError> {
        // `TurnEnd` bumps the counter *before* serialization so the
        // emitted `turn` field counts the turn that just finished — the
        // contract the RPC mode shares.
        if matches!(&event, AgentEvent::TurnEnd { .. }) {
            self.turn_count += 1;
        }

        // Serialization lives in `rpc::events` so print mode and RPC mode
        // cannot drift apart.
        for payload in
            crate::rpc::events::agent_event_to_json(&event, self.turn_count, self.last_usage)
        {
            self.observe(payload, stdout).await?;
        }

        match event {
            AgentEvent::MessageEnd { message } => {
                self.last_usage = message.usage;
                Ok(EventKind::Message(message))
            }
            AgentEvent::UserMessage(message) => Ok(EventKind::User(message)),
            AgentEvent::TurnEnd {
                message,
                tool_results,
            } => {
                if self.output_format == OutputFormat::Json {
                    self.json_events.push(json!({
                        "usage": message.usage,
                        "stop_reason": message.stop_reason,
                    }));
                }
                Ok(EventKind::TurnBoundary(tool_results))
            }
            AgentEvent::CompactionEnd {
                result: Some(entry),
                ..
            } => Ok(EventKind::Compaction(entry)),
            _ => Ok(EventKind::Quiet),
        }
    }

    async fn observe(
        &mut self,
        payload: serde_json::Value,
        stdout: &mut Stdout,
    ) -> Result<(), PrintModeError> {
        match self.output_format {
            OutputFormat::Text => {
                if let Some(delta) = reply_text_delta(&payload) {
                    // Buffer the delta and stream it incrementally so
                    // the user sees output as the model produces it.
                    // The flush at the end of the turn re-emits the
                    // buffer to guarantee a trailing newline; we avoid
                    // double-output by clearing the buffer right
                    // before flush.
                    self.text_buffer.push_str(delta);
                    let bytes = delta.as_bytes();
                    for chunk in bytes.chunks(WRITE_CHUNK) {
                        stdout.write_all(chunk).await?;
                    }
                    stdout.flush().await?;
                    self.wrote_any = true;
                }
            }
            OutputFormat::Json => {
                self.json_events.push(payload);
            }
            OutputFormat::JsonEvents => {
                let line = format!("{}\n", payload);
                stdout.write_all(line.as_bytes()).await?;
                stdout.flush().await?;
                self.wrote_any = true;
            }
        }
        Ok(())
    }

    /// Write one already-shaped object as an NDJSON line.
    ///
    /// Used for the `session` header, which is not derived from an
    /// [`AgentEvent`] and so never goes through [`EventEmitter::observe`].
    /// Silently a no-op outside `json-events`: the header belongs to the
    /// streaming feed only, and text / `json` output has its own shape.
    async fn emit_prepared(
        &mut self,
        payload: serde_json::Value,
        stdout: &mut Stdout,
    ) -> Result<(), PrintModeError> {
        if self.output_format != OutputFormat::JsonEvents {
            return Ok(());
        }
        let line = format!("{}\n", payload);
        stdout.write_all(line.as_bytes()).await?;
        stdout.flush().await?;
        self.wrote_any = true;
        Ok(())
    }

    async fn flush(&mut self, stdout: &mut Stdout) -> Result<(), PrintModeError> {
        match self.output_format {
            OutputFormat::Text => {
                // Streamed everything already; the buffer would
                // duplicate it. We only emit the trailing newline
                // when the buffer does not already end with one.
                if self.wrote_any
                    && !self.text_buffer.is_empty()
                    && !self.text_buffer.ends_with('\n')
                {
                    stdout.write_all(b"\n").await?;
                    stdout.flush().await?;
                }
                self.text_buffer.clear();
            }
            OutputFormat::Json => {
                if !self.json_events.is_empty() {
                    let aggregated = json!({
                        "events": self.json_events.clone(),
                        "turns": self.turn_count,
                    });
                    let line = format!("{}\n", aggregated);
                    stdout.write_all(line.as_bytes()).await?;
                    stdout.flush().await?;
                    self.json_events.clear();
                }
            }
            OutputFormat::JsonEvents => {
                // Each line was already flushed in `observe`; nothing to do.
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Agent construction + session handling
// ---------------------------------------------------------------------------

fn build_agent(options: &PrintModeOptions) -> Result<Agent, PrintModeError> {
    let agent_options = AgentOptions::new(
        options.model.clone(),
        options.stream_fn.clone(),
        options.system_prompt.clone(),
    )
    // Advertise the built-in tool schemas to the model and execute the
    // calls it emits for real. Without this the loop falls back to the
    // Stage 2 stub ("(stub) executed <name>") and the model sees a
    // fabricated result for every tool call.
    .with_tool_executor(options.tool_executor.clone())
    // `settings.retry` decides how many times a transient provider failure
    // restarts the assistant call before the run fails.
    .with_retry_policy(options.retry)
    // The same gate the TUI installs, so a headless run is gated the same
    // way rather than quietly getting a free pass.
    .with_before_tool_call(PermissionGate::new(options.permission_mode).into_arc());
    let mut agent = Agent::new(agent_options);
    crate::nested_tool_calls::set_agent_event_sink(agent.event_sink());
    // Same tool hooks the TUI installs: print mode loads extensions too, so a
    // `tool_call` blocker must apply here as well (LUM-1330).
    crate::extensions::hook::install_tool_hooks(&mut agent, Some(&options.extensions));
    if let Some(level) = options.thinking_level {
        // Clamp here rather than at the caller: the model is right here, and a
        // level the model cannot honour would otherwise reach the provider
        // adapters as-is.
        let supports = crate::thinking::model_supports_thinking(&options.model);
        agent.set_thinking_level(crate::thinking::clamp_thinking_level(supports, level));
    }
    Ok(agent)
}

/// Bundle of state shared between the signal handlers and the main
/// task. The handlers flip the atomic flags; the main loop polls them
/// on every event tick.
#[derive(Debug, Default)]
struct SignalState {
    /// True when `Ctrl+C` was pressed once. Used to surface the
    /// `Interrupted` exit code (130) on the next loop iteration.
    interrupted: AtomicBool,
    /// True when `Ctrl+C` was pressed twice. Triggers a hard exit
    /// without writing the session.
    terminate_now: AtomicBool,
    /// True when `SIGTERM` was observed.
    terminated: AtomicBool,
    /// Whether a SIGINT handler has been installed yet (we only
    /// install once per process).
    installed: AtomicBool,
}

/// Install `SIGINT` / `SIGTERM` handlers that flip the flags in
/// `state`. Idempotent — repeated calls after the first are no-ops.
///
/// `Err` is returned only when the underlying `tokio::signal`
/// registration fails; we never bubble signal-induced errors back to
/// the caller because the goal is "best-effort cancellation, no
/// surprises".
fn install_signal_handlers(state: Arc<SignalState>) -> Result<(), PrintModeError> {
    if state
        .installed
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Ok(());
    }

    let state_for_sigint = state.clone();
    tokio::spawn(async move {
        // SIGINT (Ctrl+C). On the first press we set the soft
        // interrupt; on the second we set the hard terminate flag
        // and exit the process from the handler.
        if let Err(err) = tokio::signal::ctrl_c().await {
            warn!("failed to install SIGINT handler: {err}");
            return;
        }
        state_for_sigint.interrupted.store(true, Ordering::SeqCst);
        // Wait for a *second* SIGINT before forcing termination.
        // This mirrors the convention in the upstream TS port: the
        // first press cancels the current turn, the second kills the
        // process.
        let _ = tokio::signal::ctrl_c().await;
        state_for_sigint.terminate_now.store(true, Ordering::SeqCst);
    });

    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let state_for_sigterm = state.clone();
        tokio::spawn(async move {
            match signal(SignalKind::terminate()) {
                Ok(mut sig) => {
                    sig.recv().await;
                    state_for_sigterm.terminated.store(true, Ordering::SeqCst);
                }
                Err(err) => {
                    warn!("failed to install SIGTERM handler: {err}");
                }
            }
        });
    }

    Ok(())
}

/// Where a session request points.
enum SessionTarget {
    /// `--session <id-or-path>` / `--continue=<id>`.
    Explicit(String),
    /// Bare `--continue`: the most recent session in the directory.
    MostRecent,
}

/// Resolve the session target into an open [`SessionWriter`], or `None`
/// when session logging is disabled.
///
/// Print mode writes to the Stage 5 `pi-session` SQLite backend, the
/// same store the TUI's `/resume` reads. A legacy Stage 4 JSONL file is
/// migrated in place (best-effort, source preserved) before the writer
/// opens — see [`migrate_legacy_jsonl`].
fn resolve_session(
    options: &PrintModeOptions,
    images: &[ImageContent],
    events: Option<SessionEventSender>,
) -> Result<Option<SessionHandle>, PrintModeError> {
    let target = match options.session.as_ref() {
        // No session requested.
        None => return Ok(None),
        // Explicit `--session <id-or-path>` / `--continue=<id>`.
        Some(Some(raw)) => SessionTarget::Explicit(raw.clone()),
        // Bare `--continue`: the most recent session in
        // `--session-dir`, falling back to a fresh one when the
        // directory is empty.
        Some(None) => SessionTarget::MostRecent,
    };

    let ResolvedSession {
        path,
        session_id,
        storage,
    } = match target {
        SessionTarget::Explicit(raw) => {
            resolve_explicit_session(&options.session_dir, &raw, options.storage)?
        }
        SessionTarget::MostRecent => match most_recent_session(&options.session_dir)? {
            Some(found) => found,
            None => {
                // One id, bound before either the path or the header uses it.
                let session_id = new_session_id();
                ResolvedSession {
                    path: new_session_path(&options.session_dir, options.storage, &session_id),
                    session_id,
                    storage: options.storage,
                }
            }
        },
    };

    // The session this turn is actually recorded under is also the id a
    // session-routed provider should see, and it can differ from the one the
    // binary picked before dispatching here (`--continue` selects an existing
    // session; a fresh id is minted otherwise).
    pi_ai::http::set_session_id(session_id.clone());

    // Load the stored conversation *before* opening the writer so a
    // read-only handle never races a writer appending to the same file. A
    // missing session yields an empty history (the writer creates it); a
    // corrupt one is logged and treated as empty rather than aborting the
    // turn.
    let history = load_history_from(&path, &session_id, storage);
    let saved_selection = crate::session_store::read_session_settings(&path).unwrap_or_default();

    let mut sink = match storage {
        StorageKind::Jsonl => {
            let header = SessionHeader::new(
                session_id.clone(),
                &std::env::current_dir().unwrap_or_default(),
            );
            SessionSink::Jsonl(
                crate::session_store::jsonl::JsonlWriter::create(&path, &header)
                    .map_err(|err| PrintModeError::Session(err.to_string()))?,
            )
        }
        StorageKind::Sqlite => {
            let writer = SessionWriter::open(&path).map_err(session_error)?;
            writer
                .write_header(SessionEntry::Header {
                    id: session_id.clone(),
                    created_at: chrono::Utc::now(),
                    version: env!("CARGO_PKG_VERSION").to_string(),
                })
                .map_err(session_error)?;
            // Derive `next_seq` from the stored rows so a continued session
            // does not collide with its own history.
            writer.resume(&session_id).map_err(session_error)?;
            SessionSink::Sqlite(writer)
        }
    };
    // `--name`: record the display name after the header exists, the same
    // way `/name` does. Setting it on a continued session renames it, which
    // is what upstream's `--name` does too.
    if let Some(name) = options.session_name.as_deref() {
        let entry = SessionEntry::Extension {
            extension: "session".into(),
            kind: "session_name".into(),
            payload: json!({ "name": name }),
        };
        SessionSink::append_entry(&mut sink, entry.clone()).map_err(PrintModeError::Session)?;
        // Both events, because they answer different questions:
        // `entry_appended` says the line reached the file, and
        // `session_info_changed` is what a listener registered for renames
        // actually receives.
        announce(
            &events,
            AgentEvent::EntryAppended {
                entry: entry.clone(),
            },
        );
        announce(
            &events,
            AgentEvent::SessionInfoChanged {
                name: Some(name.to_string()),
            },
        );
    }
    // The model / thinking level this run is on, so the next resume (here or
    // in the TypeScript build) restores them. Written before the first user
    // message of a new session, like upstream's `createAgentSession`.
    record_selection(&mut sink, &saved_selection, options, !history.is_empty());
    // Mirror the user message into the session so the store records what
    // the agent saw on the wire.
    let mut content = vec![Content::text(options.prompt.clone())];
    content.extend(images.iter().cloned().map(Content::Image));
    let user_message = Message {
        role: Role::User,
        content,
        model: None,
    };
    let entry = SessionEntry::UserMessage(user_message);
    sink.append(entry.clone())
        .map_err(PrintModeError::Session)?;
    // Announced here as well as through the handle below: the user turn is
    // written before the handle exists, and a consumer that only saw the
    // assistant entry would have a transcript missing its first line.
    announce(&events, AgentEvent::EntryAppended { entry });

    Ok(Some(SessionHandle {
        sink,
        path,
        history,
        session_id,
        events,
    }))
}

/// Write the `model_change` / `thinking_level_change` entries for this run.
///
/// A new session records both (upstream `createAgentSession`). A resumed one
/// records only what differs from what the file already says; `saved` is
/// empty for SQLite sessions, which carry no such entries, so those are only
/// written for a new session. The JSONL writer also learns the provider, so
/// assistant messages from extension providers are not stamped `unknown`.
fn record_selection(
    sink: &mut SessionSink,
    saved: &jsonl::SessionSettings,
    options: &PrintModeOptions,
    resumed: bool,
) {
    let provider = options.model.provider.0.as_str();
    if let SessionSink::Jsonl(writer) = sink {
        writer.set_provider_hint(
            Some(provider.to_string()),
            Some(options.model.api.api_id().to_string()),
        );
    }
    let mut entries = Vec::new();
    let saved_model = saved
        .model
        .as_ref()
        .is_some_and(|(p, m)| p == provider && *m == options.model.id);
    if !resumed || (matches!(sink, SessionSink::Jsonl(_)) && !saved_model) {
        entries.push(crate::session_store::model_change_entry(
            provider,
            &options.model.id,
        ));
    }
    if let Some(level) = options.thinking_level {
        let supports = crate::thinking::model_supports_thinking(&options.model);
        let level = crate::thinking::clamp_thinking_level(supports, level);
        let changed = saved.thinking_level.as_deref() != Some(level.as_str());
        if !resumed || (matches!(sink, SessionSink::Jsonl(_)) && changed) {
            entries.push(crate::session_store::thinking_level_change_entry(
                level.as_str(),
            ));
        }
    }
    for entry in entries {
        if let Err(err) = SessionSink::append_entry(sink, entry) {
            warn!("session: failed to record model/thinking selection: {err}");
        }
    }
}

/// Path for a brand-new session of `storage` in `directory`.
///
/// Takes the id rather than minting one: the file name and the header have to
/// carry the *same* id, because that is the convention upstream follows and
/// the one `--continue` and `pi session list` both rely on. Minting here
/// produced a file whose name and whose header disagreed — a session no
/// lookup by id could find again.
fn new_session_path(directory: &Path, storage: StorageKind, session_id: &str) -> PathBuf {
    directory.join(session_file_name(storage, &iso_timestamp_now(), session_id))
}

/// Resolve an explicit `--session` / `--continue=<id>` argument into the
/// `(path, session id)` pair the writer binds to.
///
/// A direct path wins over `--storage`: the user named a file, so its
/// extension decides which backend reads it. Otherwise the id is looked up
/// across *both* backends (a `--storage sqlite` run must still be able to
/// continue a JSONL session by id), and a name that matches nothing starts
/// a fresh session in the requested backend.
fn resolve_explicit_session(
    directory: &Path,
    raw: &str,
    storage: StorageKind,
) -> Result<ResolvedSession, PrintModeError> {
    let direct = Path::new(raw);
    if direct.is_file() {
        if let Some(kind) = kind_of(direct) {
            let id = latest_session_id(direct, kind)?;
            return Ok(ResolvedSession {
                path: direct.to_path_buf(),
                session_id: id,
                storage: kind,
            });
        }
    }

    if let Some(found) = find_session_by_id(directory, raw)? {
        return Ok(found);
    }

    Ok(ResolvedSession {
        path: new_session_path(directory, storage, raw),
        session_id: raw.to_string(),
        storage,
    })
}

/// Session id of the newest session stored in `path`.
fn latest_session_id(path: &Path, kind: StorageKind) -> Result<String, PrintModeError> {
    let id = match kind {
        StorageKind::Jsonl => {
            let (header, _, _) =
                jsonl::read_lines(path).map_err(|err| PrintModeError::Session(err.to_string()))?;
            header.map(|header| header.id)
        }
        StorageKind::Sqlite => SessionReader::open(path)
            .map_err(session_error)?
            .latest_session()
            .map_err(session_error)?
            .map(|session| session.id),
    };
    id.ok_or_else(|| {
        PrintModeError::Session(format!("session file {} has no sessions", path.display()))
    })
}

/// Look for `session_id` across every session file in `directory`,
/// whichever backend holds it.
fn find_session_by_id(
    directory: &Path,
    session_id: &str,
) -> Result<Option<ResolvedSession>, PrintModeError> {
    let refs =
        crate::list_resumable(directory).map_err(|err| PrintModeError::Session(err.to_string()))?;
    Ok(refs
        .into_iter()
        .find(|r| r.session_id == session_id)
        .map(|r| ResolvedSession {
            path: r.database,
            session_id: r.session_id,
            storage: r.kind,
        }))
}

/// Most recent session in `directory`, across both backends. Returns
/// `None` when the directory holds no sessions.
fn most_recent_session(directory: &Path) -> Result<Option<ResolvedSession>, PrintModeError> {
    let refs =
        crate::list_resumable(directory).map_err(|err| PrintModeError::Session(err.to_string()))?;
    Ok(refs.into_iter().next().map(|r| ResolvedSession {
        path: r.database,
        session_id: r.session_id,
        storage: r.kind,
    }))
}

/// A `--session` / `--continue` argument resolved to a concrete file.
struct ResolvedSession {
    /// File holding the session.
    path: PathBuf,
    /// Session id inside it.
    session_id: String,
    /// Which backend owns `path`.
    storage: StorageKind,
}

/// Rebuild the agent's message log from `path`, whichever backend owns it.
///
/// Read-only and deliberately forgiving: a missing file yields an empty
/// history (the writer creates it) and a corrupt one is logged and treated
/// as empty, because losing the previous turns is strictly better than
/// refusing to run the turn.
fn load_history_from(path: &Path, session_id: &str, storage: StorageKind) -> Vec<Message> {
    if !path.exists() {
        return Vec::new();
    }
    match storage {
        StorageKind::Jsonl => match jsonl::read_lines(path) {
            Ok((_, entries, _)) => {
                crate::session_store::entries_to_messages(&jsonl::to_protocol_entries(&entries))
            }
            Err(err) => {
                warn!("session: cannot read {}: {err}", path.display());
                Vec::new()
            }
        },
        StorageKind::Sqlite => match SessionReader::open(path) {
            Ok(reader) => match reader.iter_entries(session_id) {
                Ok(decoded) => crate::session_store::entries_to_messages(
                    &decoded
                        .into_iter()
                        .map(|entry| entry.entry)
                        .collect::<Vec<_>>(),
                ),
                Err(err) => {
                    warn!("session: cannot read {}: {err}", path.display());
                    Vec::new()
                }
            },
            Err(err) => {
                warn!("session: cannot read {}: {err}", path.display());
                Vec::new()
            }
        },
    }
}

/// Normalise a `pi-session` error into the print-mode error surface.
fn session_error(err: pi_session::SessionError) -> PrintModeError {
    PrintModeError::Session(err.to_string())
}

// ---------------------------------------------------------------------------
// Extension commands
// ---------------------------------------------------------------------------

/// Parse a prompt that is exactly `/name args` into its parts.
///
/// Returns `None` for anything that is not a lone slash-command prompt
/// (plain text, an empty name, a path-like `/usr/bin`).
fn extension_command_invocation(prompt: &str) -> Option<(String, &str)> {
    let rest = prompt.trim().strip_prefix('/')?;
    let (name, args) = match rest.find(char::is_whitespace) {
        Some(idx) => (&rest[..idx], rest[idx..].trim()),
        None => (rest, ""),
    };
    if name.is_empty() || name.contains('/') {
        return None;
    }
    Some((name.to_string(), args))
}

/// Run one extension command in print mode and emit its result.
///
/// The shape mirrors a normal turn: `text` prints the handler's return
/// value, `json` prints one summary object, and `json-events` prints
/// one NDJSON line of the same content. A handler that throws is
/// surfaced on stderr and returned as [`PrintModeError::Agent`] so the
/// process exits non-zero — after the structured result has already
/// been written.
async fn run_extension_command(
    options: &PrintModeOptions,
    name: &str,
    args: &str,
    mut session: Option<SessionHandle>,
    session_path: Option<PathBuf>,
) -> Result<PrintModeResult, PrintModeError> {
    let outcome = options
        .extensions
        .execute_command(name, args)
        .await
        .map_err(|err| {
            PrintModeError::Agent(format!("extension command `/{name}` failed: {err}"))
        })?;

    // Persist whatever the handler recorded before we emit, so a
    // failed command still leaves its `appendEntry` rows behind.
    persist_print_side_effects(session.as_mut(), &options.extensions);

    let text = match &outcome.result {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    };

    let mut line = match options.output_format {
        OutputFormat::Text => text,
        OutputFormat::Json => json!({
            "command": name,
            "handled": outcome.handled,
            "is_error": outcome.is_error,
            "result": outcome.result,
            "error": outcome.error,
            "turns": 0,
        })
        .to_string(),
        OutputFormat::JsonEvents => json!({
            "type": "extension_command",
            "command": name,
            "handled": outcome.handled,
            "is_error": outcome.is_error,
            "result": outcome.result,
            "error": outcome.error,
        })
        .to_string(),
    };

    let mut stdout = tokio::io::stdout();
    if !line.is_empty() {
        line.push('\n');
        stdout.write_all(line.as_bytes()).await?;
    }
    stdout.flush().await?;

    if let Some(session) = session.as_mut() {
        session.flush()?;
    }

    if outcome.is_error {
        let reason = outcome
            .error
            .clone()
            .unwrap_or_else(|| "extension command failed".into());
        eprintln!("pi: /{name}: {reason}");
        return Err(PrintModeError::Agent(reason));
    }

    Ok(PrintModeResult {
        final_message: None,
        usage: Usage::default(),
        stop_reason: StopReason::Empty,
        turns: 0,
        session_path,
        failed_response: false,
    })
}

/// Persist drained extension side effects into the SQLite session.
///
/// The host buffer is always drained, even when session logging is off,
/// so a later drain cannot see stale effects.
fn persist_print_side_effects(session: Option<&mut SessionHandle>, runtime: &ExtensionRuntime) {
    let effects = runtime.drain_side_effects();
    let Some(session) = session else {
        return;
    };
    let mut append = |kind: &str, payload: serde_json::Value| {
        if let Err(err) = session.sink.append(SessionEntry::Extension {
            extension: "extension".into(),
            kind: kind.into(),
            payload,
        }) {
            warn!("session: failed to append extension `{kind}` entry: {err}");
        }
    };
    for entry in &effects.entries {
        append(&entry.custom_type, entry.data.clone());
    }
    for message in &effects.messages {
        append("message", message.clone());
    }
    for user_message in &effects.user_messages {
        append(
            "user_message",
            serde_json::to_value(user_message).unwrap_or_default(),
        );
    }
    if let Some(name) = &effects.session_name {
        append("session_name", json!(name));
    }
}

/// Where a print-mode run appends its transcript.
///
/// The enum is the whole point of `--storage`: the default is upstream's
/// append-only JSONL, and SQLite stays available for callers that want the
/// database the interactive TUI and `/tree` read. Both expose the same two
/// operations, so nothing above this type has to branch on the backend.
enum SessionSink {
    /// Upstream v3 JSONL, one line per entry.
    Jsonl(crate::session_store::jsonl::JsonlWriter),
    /// The `pi-session` SQLite database.
    Sqlite(SessionWriter),
}

/// Where the session layer announces what it persisted.
///
/// The agent's own events reach stdout through `Agent::subscribe`; the
/// session layer is a separate seam, so its events go down their own
/// channel and are drained by the same loop. One sink per run, shared with
/// [`resolve_session`] via a clone of the sender.
type SessionEventSender = tokio::sync::mpsc::UnboundedSender<AgentEvent>;

/// Write every queued session-layer event to stdout.
///
/// The main loop drains the channel as it runs, but the run can end with
/// events still queued — a `TurnEnd` appends an entry and returns
/// immediately after. Anything left here would otherwise be dropped, and an
/// `entry_appended` that never arrives is indistinguishable from an entry
/// that was never written.
async fn drain_session_events(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
    emitter: &mut EventEmitter,
    stdout: &mut tokio::io::Stdout,
) -> Result<(), PrintModeError> {
    while let Ok(event) = rx.try_recv() {
        emitter.handle_event(event, stdout).await?;
    }
    Ok(())
}

/// Send a session-layer event, ignoring a closed receiver.
///
/// A dropped event is not worth failing a turn over: the transcript is
/// already durable, and the consumer that closed the channel has stopped
/// listening.
fn announce(sender: &Option<SessionEventSender>, event: AgentEvent) {
    if let Some(sender) = sender {
        let _ = sender.send(event);
    }
}

impl SessionSink {
    /// Append one entry by reference.
    ///
    /// The `SessionHandle` wrapper takes ownership (so it can announce the
    /// entry); this borrowed form is for the writes that happen before the
    /// handle exists.
    fn append_entry(sink: &mut Self, entry: SessionEntry) -> Result<(), String> {
        match sink {
            // The written wire entry is only of interest to a caller that
            // keeps a mirror of the transcript; print mode re-reads the
            // file instead, so the id it was given is dropped here.
            SessionSink::Jsonl(writer) => writer
                .append(&entry)
                .map(|_| ())
                .map_err(|err| err.to_string()),
            SessionSink::Sqlite(writer) => writer.append(entry).map_err(|err| err.to_string()),
        }
    }

    /// Append one entry.
    fn append(&mut self, entry: SessionEntry) -> Result<(), String> {
        match self {
            // The written wire entry is only of interest to a caller that
            // keeps a mirror of the transcript; print mode re-reads the
            // file instead, so the id it was given is dropped here.
            SessionSink::Jsonl(writer) => writer
                .append(&entry)
                .map(|_| ())
                .map_err(|err| err.to_string()),
            SessionSink::Sqlite(writer) => writer.append(entry).map_err(|err| err.to_string()),
        }
    }

    /// Make everything written so far durable.
    fn flush(&mut self) -> Result<(), String> {
        match self {
            // `JsonlWriter::append` already flushes per entry; this is a
            // no-op that keeps the two backends interchangeable.
            SessionSink::Jsonl(_) => Ok(()),
            SessionSink::Sqlite(writer) => writer
                .checkpoint()
                .map(|_| ())
                .map_err(|err| err.to_string()),
        }
    }
}

/// Open session the driver appends to, plus the history the agent starts
/// from.
struct SessionHandle {
    sink: SessionSink,
    path: PathBuf,
    history: Vec<Message>,
    /// Id of the session the handle is attached to, for the `--mode
    /// json-events` header line.
    session_id: String,
    /// Where `entry_appended` / `session_info_changed` go. `None` when
    /// the caller only wants the transcript (the TUI writes its own).
    events: Option<SessionEventSender>,
}

impl SessionHandle {
    /// Append an assistant message to the session. Failures are logged
    /// and swallowed so a session write never aborts the turn (matches
    /// the TS behaviour).
    fn append_assistant(&mut self, message: AssistantMessage) {
        self.append(SessionEntry::AssistantMessage(message));
    }

    /// Append a tool result message (role `tool`) as its session entry.
    fn append_tool_result(&mut self, message: &Message) {
        self.append(crate::session_store::entry_from_message(message));
    }

    /// Append any entry and announce it on the session event channel.
    ///
    /// Every persisted entry produces an `entry_appended`, which is what
    /// lets an external consumer mirror the transcript without re-reading
    /// the file — and notice a write that did *not* happen.
    fn append(&mut self, entry: SessionEntry) {
        match self.sink.append(entry.clone()) {
            Ok(()) => announce(&self.events, AgentEvent::EntryAppended { entry }),
            Err(err) => warn!("session: failed to append entry: {err}"),
        }
    }

    /// Make the transcript durable so the next `--continue` sees it.
    fn flush(&mut self) -> Result<(), PrintModeError> {
        self.sink.flush().map_err(PrintModeError::Session)
    }
}

fn map_agent_error(err: AgentError) -> AgentError {
    err
}

fn default_session_dir() -> PathBuf {
    crate::paths::default_session_dir()
}

fn new_session_id() -> String {
    crate::session_store::new_session_id()
}

/// Translate an [`AgentError`] into the [`PrintModeError`] the public
/// surface uses. Kept here so the test module can assert the mapping.
#[allow(dead_code)]
fn classify_agent_error(err: AgentError) -> PrintModeError {
    PrintModeError::Agent(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_command_invocation_parses_name_and_args() {
        assert_eq!(
            extension_command_invocation("/echo"),
            Some(("echo".to_string(), ""))
        );
        assert_eq!(
            extension_command_invocation("  /echo  hello world  "),
            Some(("echo".to_string(), "hello world"))
        );
        assert_eq!(
            extension_command_invocation("/echo\targ"),
            Some(("echo".to_string(), "arg"))
        );
    }

    #[test]
    fn extension_command_invocation_ignores_non_commands() {
        for prompt in ["hello", "/", "/usr/bin/ls", "//echo"] {
            assert_eq!(extension_command_invocation(prompt), None, "{prompt}");
        }
    }

    #[test]
    fn output_format_display_matches_value_enum() {
        assert_eq!(OutputFormat::Text.to_string(), "text");
        assert_eq!(OutputFormat::Json.to_string(), "json");
        assert_eq!(OutputFormat::JsonEvents.to_string(), "json-events");
    }

    #[test]
    fn ordinary_failures_all_exit_one_like_upstream() {
        use crate::exit_codes;
        use std::io;
        assert_eq!(
            PrintModeError::File(FileError::NotFound {
                path: PathBuf::from("/missing")
            })
            .exit_code(),
            exit_codes::FAILURE
        );
        assert_eq!(
            PrintModeError::AgentSetup("x".into()).exit_code(),
            exit_codes::FAILURE
        );
        assert_eq!(
            PrintModeError::Agent("x".into()).exit_code(),
            exit_codes::FAILURE
        );
        assert_eq!(
            PrintModeError::Session("x".into()).exit_code(),
            exit_codes::FAILURE
        );
        assert_eq!(
            PrintModeError::Stdout(io::Error::from(io::ErrorKind::BrokenPipe)).exit_code(),
            exit_codes::FAILURE
        );
        assert_eq!(
            PrintModeError::MaxTurnsExceeded { max: 2 }.exit_code(),
            exit_codes::FAILURE
        );
    }

    #[test]
    fn signals_keep_the_shell_convention() {
        use crate::exit_codes;
        assert_eq!(PrintModeError::Interrupted.exit_code(), exit_codes::SIGINT);
        assert_eq!(PrintModeError::Terminated.exit_code(), exit_codes::SIGTERM);
    }

    #[test]
    fn legacy_sysexits_codes_are_reproducible() {
        use crate::exit_codes;
        // The mapping `PI_LEGACY_SYSEXITS=1` restores, asserted through
        // the explicit-flag helper so the tests stay deterministic; the
        // environment variable itself is exercised end to end by
        // `tests/exit_codes.rs`, which spawns the binary.
        for legacy in [64u8, 65, 66, 69, 70, 74, 78] {
            assert_eq!(exit_codes::flatten_with(false, legacy), 1);
            assert_eq!(exit_codes::flatten_with(true, legacy), legacy);
        }
    }

    /// `--print` writes the reply, not the model's chain of thought. Both
    /// arrive in the same `assistantMessageEvent` envelope, so the emitter has
    /// to switch on the inner `type` and not just read `delta`: a reasoning
    /// model used to leak its thinking into stdout.
    #[test]
    fn only_text_deltas_are_reply_output() {
        let text = serde_json::json!({
            "type": "message_update",
            "assistantMessageEvent": {"type": "text_delta", "delta": "PONG"},
        });
        assert_eq!(reply_text_delta(&text), Some("PONG"));

        let thinking = serde_json::json!({
            "type": "message_update",
            "assistantMessageEvent": {
                "type": "thinking_delta",
                "delta": "The user wants exactly PONG.",
            },
        });
        assert_eq!(
            reply_text_delta(&thinking),
            None,
            "reasoning must not reach stdout"
        );

        let tool_call = serde_json::json!({
            "type": "message_update",
            "assistantMessageEvent": {
                "type": "toolcall_delta",
                "index": 0,
                "id": "call-1",
                "name": "read",
                "arguments_delta": "{}",
            },
        });
        assert_eq!(reply_text_delta(&tool_call), None);

        let other = serde_json::json!({"type": "turn_start"});
        assert_eq!(reply_text_delta(&other), None);
    }

    #[test]
    fn max_turns_exceeded_triggers_after_increment() {
        let mut emitter = EventEmitter::new(OutputFormat::Json, 2);
        assert!(!emitter.max_turns_exceeded());
        emitter.turn_count = 2;
        assert!(emitter.max_turns_exceeded());
    }
}
