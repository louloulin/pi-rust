//! Local `!` / `!!` shell command runner.
//!
//! Migrated from `interactive.rs:L1116-L1286` on 2026-09-26 (PR1 of the
//! M1 single-file split; see `docs/API_STABILITY.md` §"interactive
//! module" and `scripts/architecture_no_regression.sh`).
//!
//! The `!` and `!!` commands run on a background task so the render
//! loop keeps reading keys while the command executes; `Esc` sets the
//! shared abort flag and the executor kills the child's process group.
//! Execution goes through [`crate::tools::execute_bash_command`] (upstream
//! `AgentSession.executeBash`), so the output is stripped of ANSI escapes,
//! binary garbage and `\r` before it is shown, and the settings
//! `shellPath` / `shellCommandPrefix` apply. One command at a
//! time, mirroring upstream's `session.isBashRunning`. The finished
//! outcome lands in the transcript through the same `InteractiveToolRenderer`
//! path the model's tool calls use, so collapsed preview, `Ctrl+O` and
//! click-to-expand all apply for free.

use std::env;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use pi_agent_core::Agent;
use pi_protocol::{BashExecutionMessage, Content, ToolCall, ToolResult};
use pi_tui::app::App;
use pi_tui::ToolBlockRenderer;
use tokio::sync::mpsc;
use tokio::sync::Mutex as AsyncMutex;

use super::InteractiveOptions;

use crate::tools::{
    execute_bash_command, AbortLike, BashExecution, InteractiveToolRenderer, ToolError,
};

/// State for the local `!` / `!!` command that is currently running.
#[derive(Default)]
pub(super) struct BashRunner {
    run: Option<BashRun>,
    /// Finished runs not yet written to the session. Upstream defers
    /// `recordBashResult` while the agent streams, so a `!cmd` result cannot
    /// land between a tool call and its result; they are released by
    /// [`BashRunner::take_recordable`] once the agent is idle.
    finished: Vec<BashExecutionMessage>,
}

struct BashRun {
    /// Set to `true` by `Esc`; the tool polls it and kills the child.
    abort: Arc<AtomicBool>,
    /// Delivers the finished command's outcome back to the render loop.
    rx: mpsc::UnboundedReceiver<BashOutcome>,
    /// The command text, echoed in the transcript header.
    command: String,
    /// `!!` — the result is kept out of the agent message log.
    excluded: bool,
}

pub(in crate::interactive) struct BashOutcome {
    result: Result<BashExecution, ToolError>,
    elapsed_ms: u64,
}

impl BashRunner {
    /// Whether a command is still in flight (finished-but-unpolled counts as
    /// running, so a second submission is refused until the block is shown).
    pub(super) fn is_running(&self) -> bool {
        self.run.is_some()
    }

    /// Start `command` on a background task. Returns immediately; the outcome
    /// arrives on [`BashRunner::poll`] / [`BashRunner::wait`].
    pub(super) fn start(&mut self, command: String, excluded: bool) {
        let abort = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::unbounded_channel();
        let abort_for_task = abort.clone();
        let command_for_task = command.clone();
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            let result = execute_bash_command(
                &command_for_task,
                None,
                AbortLike::from_flag(abort_for_task),
            )
            .await;
            let _ = tx.send(BashOutcome {
                result,
                elapsed_ms: started.elapsed().as_millis() as u64,
            });
        });
        self.run = Some(BashRun {
            abort,
            rx,
            command,
            excluded,
        });
    }

    /// Record a command an extension answered through `user_bash`
    /// (`{ result }`) instead of running it. The outcome is queued like a
    /// finished run, so [`BashRunner::poll`] renders it on the next frame.
    pub(super) fn start_with_result(
        &mut self,
        command: String,
        excluded: bool,
        result: &serde_json::Value,
    ) {
        let (tx, rx) = mpsc::unbounded_channel();
        let _ = tx.send(BashOutcome {
            result: Ok(BashExecution {
                output: result
                    .get("output")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                exit_code: result
                    .get("exitCode")
                    .and_then(serde_json::Value::as_i64)
                    .and_then(|code| i32::try_from(code).ok()),
                cancelled: result
                    .get("cancelled")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
                truncated: result
                    .get("truncated")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
                full_output_path: result
                    .get("fullOutputPath")
                    .and_then(serde_json::Value::as_str)
                    .map(PathBuf::from),
                truncation: None,
            }),
            elapsed_ms: 0,
        });
        self.run = Some(BashRun {
            abort: Arc::new(AtomicBool::new(false)),
            rx,
            command,
            excluded,
        });
    }

    /// Request cancellation of the running command (upstream
    /// `session.abortBash()`, `interactive-mode.ts:2858`).
    pub(super) fn cancel(&mut self) {
        if let Some(run) = &self.run {
            run.abort.store(true, Ordering::SeqCst);
        }
    }

    /// Fold a finished command into the transcript. Returns `true` once the run
    /// was consumed, so the render loop knows there is nothing left to poll.
    pub(super) fn poll(&mut self, app: &mut App, width: u16) -> bool {
        let Some(run) = self.run.as_mut() else {
            return true;
        };
        match run.rx.try_recv() {
            Ok(outcome) => {
                let run = self.run.take().expect("checked above");
                push_bash_block(app, &run.command, run.excluded, &outcome, width);
                self.finished
                    .extend(bash_message(&run.command, run.excluded, &outcome));
                true
            }
            Err(mpsc::error::TryRecvError::Empty) => false,
            Err(mpsc::error::TryRecvError::Disconnected) => {
                self.run = None;
                true
            }
        }
    }

    /// Await the running command and fold it into the transcript. Used by
    /// tests and any one-shot caller that has nothing else to poll.
    #[cfg(test)]
    pub(super) async fn wait(&mut self, app: &mut App, width: u16) {
        let Some(run) = self.run.as_mut() else {
            return;
        };
        let outcome = run.rx.recv().await;
        let Some(run) = self.run.take() else {
            return;
        };
        if let Some(outcome) = outcome {
            push_bash_block(app, &run.command, run.excluded, &outcome, width);
            self.finished
                .extend(bash_message(&run.command, run.excluded, &outcome));
        }
    }

    /// The finished runs ready to be recorded in the session: all of them
    /// while the agent is idle, none while it streams.
    pub(super) fn take_recordable(&mut self, agent_busy: bool) -> Vec<BashExecutionMessage> {
        if agent_busy {
            return Vec::new();
        }
        std::mem::take(&mut self.finished)
    }
}

/// The session record for a finished run (`recordBashResult`). A run that
/// failed to start has no result to record, like upstream, where
/// `executeBash` throws before recording.
fn bash_message(
    command: &str,
    excluded: bool,
    outcome: &BashOutcome,
) -> Option<BashExecutionMessage> {
    let (output, exit_code, cancelled, truncated, full_output_path) = match &outcome.result {
        Ok(run) => (
            run.output.clone(),
            run.exit_code,
            run.cancelled,
            run.truncated,
            run.full_output_path
                .as_ref()
                .map(|path| path.display().to_string()),
        ),
        Err(ToolError::Aborted) => (String::new(), None, true, false, None),
        Err(_) => return None,
    };
    Some(BashExecutionMessage {
        command: command.to_string(),
        output,
        exit_code,
        cancelled,
        truncated,
        full_output_path,
        timestamp: chrono::Utc::now().timestamp_millis(),
        exclude_from_context: excluded,
    })
}

/// Write finished `!cmd` runs to the session file and, unless `!!`, into the
/// agent's history so the next prompt sees them (`recordBashResult`).
pub(super) async fn record_bash_messages(
    options: &InteractiveOptions,
    agent: &Arc<AsyncMutex<Agent>>,
    messages: Vec<BashExecutionMessage>,
) {
    for bash in messages {
        if let Some(store) = options.session_transcript.as_ref() {
            if let Err(err) = store.lock().append(bash.to_entry()) {
                eprintln!("pi: failed to record bash execution: {err}");
            }
        }
        if let Some(message) = bash.context_message() {
            agent.lock().await.state_mut().messages.push(message);
        }
    }
}

/// Render a finished `!` / `!!` command into the transcript.
///
/// The block goes through the same rich renderer the model's tool calls use
/// ([`crate::tools::InteractiveToolRenderer`]) and the same App-side
/// finalizer (`MessageView::finish_tool_execution_with_lines`), so the
/// collapsed preview, `Ctrl+O` and click-to-expand all apply for free.
///
/// This only draws the block; recording the run in the session and the
/// agent's history is [`record_bash_messages`]. `excluded` is recorded on the
/// block's details so the two forms stay distinguishable without changing the
/// transcript text.
pub(super) fn push_bash_block(
    app: &mut App,
    command: &str,
    excluded: bool,
    outcome: &BashOutcome,
    width: u16,
) {
    let mut details = serde_json::Map::new();
    let (text, is_error) = match &outcome.result {
        Ok(run) => {
            if let Some(truncation) = &run.truncation {
                details.insert("truncation".into(), serde_json::json!(truncation));
            }
            if let Some(path) = &run.full_output_path {
                details.insert(
                    "fullOutputPath".into(),
                    serde_json::json!(path.display().to_string()),
                );
            }
            bash_block_text(run)
        }
        Err(ToolError::Aborted) => ("Command aborted".to_string(), true),
        Err(err) => (err.to_string(), true),
    };
    // No `elapsed_ms` detail: the transcript block already ends with the
    // `Took Xs` footer stamped from `outcome.elapsed_ms` below, and the
    // detail made the bash renderer print a second duration row.
    details.insert("exclude_from_context".into(), serde_json::json!(excluded));
    let details = Some(serde_json::Value::Object(details));

    let call = ToolCall {
        id: next_bash_call_id(),
        name: "bash".to_string(),
        arguments: serde_json::json!({ "command": command }),
    };
    let result = ToolResult {
        tool_call_id: call.id.clone(),
        content: Box::new(Content::text(text.clone())),
        is_error,
        details,
        added_tool_names: None,
        images: Vec::new(),
    };

    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut renderer = InteractiveToolRenderer::new(cwd);
    renderer.begin_tool(&call);
    let block = renderer.finish_tool(&result, width);

    let messages = app.messages_mut();
    messages.start_tool_execution(&call.id, "bash", command);
    messages.finish_tool_execution_with_lines(&call.id, outcome.elapsed_ms, &text, is_error, block);
}

/// The transcript text for a finished user command, with the same status
/// lines the `bash` tool appends: `Command aborted` for a cancelled run and
/// `Command exited with code N` for a failure.
fn bash_block_text(run: &BashExecution) -> (String, bool) {
    let append = |status: String| {
        if run.output.is_empty() {
            status
        } else {
            format!("{}\n\n{status}", run.output)
        }
    };
    if run.cancelled {
        return (append("Command aborted".to_string()), true);
    }
    match run.exit_code {
        Some(0) => (
            if run.output.is_empty() {
                "(no output)".to_string()
            } else {
                run.output.clone()
            },
            false,
        ),
        Some(code) => (append(format!("Command exited with code {code}")), true),
        None => (
            append("Command terminated without an exit code".to_string()),
            true,
        ),
    }
}

/// The `content` array an upstream `renderResult` receives.
///
/// Upstream's `AgentToolResult.content` is an array of typed blocks
/// (`{type:"text",text}` / `{type:"image",data,mimeType}`), and a renderer
/// that walks it reads `.type` — so a bare string would break
/// `result.content[0].text`. The wire [`ToolResult`] carries one [`Content`],
/// which is folded back into that array shape here.
fn pi_protocol_content(result: &ToolResult) -> serde_json::Value {
    match result.content.as_ref() {
        Content::Text(text) => serde_json::json!([{ "type": "text", "text": text.text }]),
        Content::Image(image) => serde_json::json!([{
            "type": "image",
            "data": image.data,
            "mimeType": image.mime_type,
        }]),
        other => serde_json::json!([{ "type": "text", "text": format!("{other:?}") }]),
    }
}

fn next_bash_call_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    format!("local-bash-{}", SEQ.fetch_add(1, Ordering::Relaxed))
}

// ---------------------------------------------------------------------------
// Extension tool renderers
// ---------------------------------------------------------------------------

/// Render rows for tools whose `renderCall` / `renderResult` the extension
/// shipped, on the frame loop.
///
/// ## Why this cannot be a `ToolBlockRenderer`
///
/// [`pi_tui::ToolBlockRenderer`] is a synchronous trait: the App calls
/// `begin_tool` / `finish_tool` from inside its own event-apply pass and
/// paints whatever comes back in the same frame. Running an extension's
/// `renderCall` means crossing into QuickJS and awaiting the runtime mutex,
/// which a synchronous callback cannot do. The two halves therefore split:
///
/// * the App's own renderer keeps painting the *built-in* row, so a tool the
///   extensions did not touch — and the moment before their component is
///   ready — still reads correctly;
/// * this pump asks the extension host for the same call's component on the
///   next tick and writes the resulting lines into the *same* block through
///   [`pi_tui::MessageView::attach_tool_header`], overwriting the built-in
///   header rather than adding a second row.
///
/// ## Why a cache pump and not a `Component`
///
/// The same reason `ctx.ui.custom` works this way: the component is a live
/// JavaScript object, so the only thing that can cross the boundary is a
/// numeric id, and the only side that can call `render(width)` is the one
/// holding the QuickJS context. So this pump holds the ids and calls
/// [`pi_extensions::JsComponent::render`] per frame, exactly as
/// [`RegionPump`](crate::extensions::ui_bridge::RegionPump) does for regions.
///
/// ## Lifecycle
///
/// 1. `begin_tool` fires on the App's drain; the pump notices a new
///    in-flight call id and asks the host for its `renderCall` component.
/// 2. A new result lands; the pump renders `renderResult` and writes the body
///    into the finished block once, then releases both the component and the
///    shim's per-row state.
///
/// A tool that declared no renderer answers `NotRegistered` and the pump
/// simply stops tracking that id — the built-in row it already painted is
/// the final answer.
pub(super) struct ExtensionToolRenderPump {
    /// Working directory handed to the renderer's `context.cwd`.
    cwd: PathBuf,
    /// Calls the pump has asked about, keyed by call id: `(tool name, call
    /// component id, header lines already written)`.
    ///
    /// `None` for the component id means "the host answered NotRegistered (or
    /// failed), stop asking".
    inflight: std::collections::HashMap<String, TrackedToolCall>,
    /// The last width every component was rendered at, so a resize re-renders
    /// the in-flight ones instead of leaving the previous geometry on screen.
    width: u16,
}

struct TrackedToolCall {
    name: String,
    /// `Some` once the host produced a `renderCall` component.
    call_component: Option<pi_extensions::JsComponent>,
    /// `renderShell` the declaration carried. Held on the tracked call so a
    /// row that learns it from the *call* renderer still has it when the
    /// result lands, and vice versa.
    shell: pi_extensions::ToolRenderShell,
}

impl ExtensionToolRenderPump {
    /// A pump that has not asked about any call yet.
    pub(super) fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            inflight: std::collections::HashMap::new(),
            width: 0,
        }
    }

    /// Ask the host for the components of every in-flight call the renderer
    /// has not answered for yet, and re-render the ones it already has.
    ///
    /// `host` is `None` when extensions are disabled, in which case every
    /// tracked call is dropped: there is nobody to ask.
    pub(super) async fn pump(
        &mut self,
        app: &mut App,
        host: Option<&pi_extensions::JsExtensionHost>,
        width: u16,
    ) {
        // Results first: a call that finished since the last tick is no longer
        // in flight, and its `renderResult` has to run before the in-flight
        // walk below (which would otherwise never see it).
        let finished = app.take_finished_tool_results();
        let Some(host) = host else {
            self.inflight.clear();
            // No extensions: the built-in rendering the App already painted is
            // the final answer, so the rows are forgotten immediately.
            for result in &finished {
                app.messages_mut()
                    .forget_finished_tool(&result.tool_call_id);
            }
            return;
        };
        self.render_finished(app, host, &finished, width).await;
        let pending = app.messages().pending_tool_ids();
        self.retain_pending(&pending);
        // A tool that finished between two pumps is no longer in
        // `pending_tool_ids`, and its header write is done by the result path
        // below before this point.
        for call_id in &pending {
            if !self.inflight.contains_key(call_id) {
                let Some(name) = app.messages().tool_stream_name(call_id) else {
                    continue;
                };
                // Built before the entry borrow so `self.context` can take
                // `&self` while `inflight` is not yet mutably held.
                let context = self.context(app, call_id, &name, false);
                let rendered = host
                    .render_tool(
                        &name,
                        pi_extensions::ToolRenderSlot::Call,
                        &serde_json::Value::Null,
                        &context,
                    )
                    .await;
                // The shell decision is carried by every answer, including
                // `NotRegistered`: a tool that declared `renderShell: "self"`
                // but only a `renderResult` still owns the frame while its
                // call is in flight, so the host must not paint its own.
                let shell = match &rendered {
                    pi_extensions::ToolRender::Rendered { shell, .. } => *shell,
                    pi_extensions::ToolRender::NotRegistered { shell } => *shell,
                    pi_extensions::ToolRender::Failed(_) => pi_extensions::ToolRenderShell::Default,
                };
                let entry =
                    self.inflight
                        .entry(call_id.clone())
                        .or_insert_with(|| TrackedToolCall {
                            name: name.clone(),
                            call_component: None,
                            shell,
                        });
                entry.shell = shell;
                app.messages_mut().set_tool_self_shell(
                    call_id,
                    shell == pi_extensions::ToolRenderShell::SelfRender,
                );
                if let pi_extensions::ToolRender::Rendered { component, .. } = rendered {
                    entry.call_component = Some(component);
                }
            }
        }
        self.width = width;
        // The component returns strings with the theme's SGR escapes already
        // in them (that is what `theme.fg(..)` produces on the JS side).
        // Parsing them back into spans is what keeps the colours; a plain
        // theme yields plain spans, which is correct.
        let palette = pi_tui::utils::ansi_spans::PaletteSpans::from_theme(app.theme());
        // Render every tracked call component for this frame's width and write
        // the lines back as the block header.
        let ids: Vec<String> = self.inflight.keys().cloned().collect();
        for call_id in ids {
            let Some(entry) = self.inflight.get(&call_id) else {
                continue;
            };
            let Some(component) = entry.call_component.as_ref() else {
                continue;
            };
            let rendered = component.render(width).await;
            if rendered.lines.is_empty() {
                continue;
            }
            let lines: Vec<pi_tui::styled::StyledLine> = rendered
                .lines
                .iter()
                .map(|line| palette.line(line))
                .collect();
            app.messages_mut().attach_tool_header(&call_id, lines);
        }
    }

    /// Run `renderResult` for every tool that finished since the last tick
    /// and write the component's lines into the finished block.
    ///
    /// A tool that declared no `renderResult` (or whose component failed) is
    /// dropped from `inflight` so its `renderCall` component is disposed and
    /// the shim's per-row state is released — the built-in body the App
    /// painted stays on screen.
    async fn render_finished(
        &mut self,
        app: &mut App,
        host: &pi_extensions::JsExtensionHost,
        finished: &[pi_tui::FinishedToolResult],
        width: u16,
    ) {
        let palette = pi_tui::utils::ansi_spans::PaletteSpans::from_theme(app.theme());
        for result in finished {
            // A synthetic call id the App never tracked names no tool, and a
            // call the pump never asked about has nothing to release.
            let name = if result.tool_name.is_empty() {
                self.inflight
                    .remove(&result.tool_call_id)
                    .map(|entry| entry.name)
            } else {
                Some(result.tool_name.clone())
            };
            let Some(name) = name else {
                app.messages_mut()
                    .forget_finished_tool(&result.tool_call_id);
                continue;
            };
            // Drop the call component; the row is finished and a result
            // renderer that wants the previous component reads it through
            // `context.lastComponent` on the shim side, not from here. The
            // tracked shell is kept as the fallback when the result slot has
            // no renderer of its own to state the declaration again.
            let mut shell = pi_extensions::ToolRenderShell::Default;
            if let Some(entry) = self.inflight.remove(&result.tool_call_id) {
                shell = entry.shell;
                if let Some(component) = entry.call_component {
                    component.dispose().await;
                }
            }
            let context = serde_json::json!({
                "toolCallId": result.tool_call_id,
                "args": serde_json::Value::Null,
                "cwd": self.cwd.to_string_lossy(),
                "executionStarted": true,
                "argsComplete": true,
                "expanded": app.tools_expanded(),
                "isPartial": false,
                "showImages": false,
                "isError": result.result.is_error,
            });
            let payload = serde_json::json!({
                "result": {
                    "content": pi_protocol_content(&result.result),
                    "details": result.result.details,
                    "isError": result.result.is_error,
                },
                "options": { "expanded": app.tools_expanded(), "isPartial": false },
            });
            match host
                .render_tool(
                    &name,
                    pi_extensions::ToolRenderSlot::Result,
                    &payload,
                    &context,
                )
                .await
            {
                pi_extensions::ToolRender::Rendered {
                    component,
                    shell: result_shell,
                } => {
                    // The declaration is authoritative: both slots report the
                    // same `renderShell`, so the result answer is the one that
                    // decides how the block's body is framed. It has to be
                    // written before the body so the first painted frame is
                    // already correct.
                    shell = result_shell;
                    app.messages_mut().set_tool_self_shell(
                        &result.tool_call_id,
                        shell == pi_extensions::ToolRenderShell::SelfRender,
                    );
                    let rendered = component.render(width).await;
                    let lines: Vec<pi_tui::styled::StyledLine> = rendered
                        .lines
                        .iter()
                        .map(|line| palette.line(line))
                        .collect();
                    // An empty answer is attached as an empty body rather
                    // than skipped: a `renderShell: "self"` renderer that
                    // paints nothing means the row takes no space
                    // (`tool-execution.ts:397-399` `hideComponent`), while
                    // skipping would leave the host's built-in body on screen
                    // and contradict the renderer.
                    if !lines.is_empty() || shell == pi_extensions::ToolRenderShell::SelfRender {
                        app.messages_mut()
                            .attach_tool_body(&result.tool_call_id, lines);
                    }
                    component.dispose().await;
                }
                pi_extensions::ToolRender::NotRegistered {
                    shell: result_shell,
                } => {
                    // No result renderer to restate the declaration: the
                    // call slot's answer (or the absence of one) stands, but
                    // the call slot may never have run (a result that
                    // outlived its call). Apply whatever the declaration
                    // said so the row still hides the host shell.
                    shell = result_shell;
                    app.messages_mut().set_tool_self_shell(
                        &result.tool_call_id,
                        shell == pi_extensions::ToolRenderShell::SelfRender,
                    );
                }
                pi_extensions::ToolRender::Failed(_) => {
                    let _ = shell;
                }
            }
            // The row is done: no further render can want it.
            host.release_tool_render(&name, &result.tool_call_id).await;
            app.messages_mut()
                .forget_finished_tool(&result.tool_call_id);
        }
    }

    /// Forget calls the App no longer has in flight, disposing their
    /// components.
    fn retain_pending(&mut self, pending: &[String]) {
        if self.inflight.is_empty() {
            return;
        }
        let live: std::collections::HashSet<&String> = pending.iter().collect();
        let stale: Vec<String> = self
            .inflight
            .keys()
            .filter(|id| !live.contains(id))
            .cloned()
            .collect();
        for id in stale {
            if let Some(entry) = self.inflight.remove(&id) {
                if let Some(component) = entry.call_component {
                    // Detached from the frame loop; hand the JS object back so
                    // the shim can drop it. Never awaited to completion — a
                    // broken `dispose` must not stall a frame.
                    tokio::spawn(async move { component.dispose().await });
                }
            }
        }
    }

    /// The `ToolRenderContext` scalars for one call.
    fn context(&self, app: &App, call_id: &str, name: &str, is_result: bool) -> serde_json::Value {
        let _ = name;
        serde_json::json!({
            "toolCallId": call_id,
            "args": serde_json::Value::Null,
            "cwd": self.cwd.to_string_lossy(),
            "executionStarted": true,
            "argsComplete": true,
            "expanded": app.tools_expanded(),
            "isPartial": false,
            "showImages": false,
            "isError": false,
            // Present only so a renderer reading it during the call slot sees
            // a boolean rather than `undefined`; the result path supplies the
            // real value through the payload's `options`.
            "resultPending": !is_result,
        })
    }
}
