//! Agent event ingestion.
//!
//! [`App::drain_agent_events`] funnels every queued [`AgentEvent`] from
//! the agent's broadcast channel through [`App::apply_event`], which is
//! the single sink that updates the message view, the status bar, the
//! turn-usage cache, and the pending-error slot.
//!
//! The event handler lives here so [`super::App`] stays focused on the
//! per-frame rendering surface; the message view + tool-block renderer
//! already do most of the heavy lifting, so the body is mostly a long
//! `match` over `AgentEvent`.
//!
//! # Extension subscription surface
//!
//! [`AgentEventHandler`] is the public trait extensions and overlays
//! implement to receive typed callbacks for each stage of a turn.
//! [`AgentEventRouter`] owns the fan-out list and dispatches events to
//! every subscriber; [`default_router`] returns an empty router that
//! callers can `.push(...)` handlers onto. These three types are
//! additive — the existing [`App::apply_event`] pipeline still owns the
//! message view + status bar; the router only forwards to extra
//! subscribers.

use std::sync::atomic::Ordering;
use std::time::Instant;

use pi_agent_core::{AgentEvent, AssistantMessageUpdate};
use pi_protocol::{
    AssistantMessage, Content, Message, SessionEntry, StopReason, ToolCall, ToolResult, Usage,
};
use tokio::sync::mpsc;

use super::{App, FinishedToolResult, TurnUsage};
use crate::components::message::MessageItem;
use crate::theme::ThemeColor;
use crate::utils::styled::{SpanStyle, StyledLine, StyledSpan};

impl App {
    /// Render an agent error as a persistent chat block.
    ///
    /// The status flash alone is not enough: it expires after a beat, so a
    /// provider failure — a 429, a quota wall, an unreachable endpoint —
    /// leaves a turn that stopped with no explanation anywhere on screen.
    /// Upstream keeps the provider's own wording in the transcript
    /// (`interactive-mode.ts`), and so does this.
    fn push_error_block(&mut self, message: &str) {
        let mut style = SpanStyle::fg(ThemeColor::Error);
        style.bold = true;
        let line: StyledLine = vec![StyledSpan {
            text: format!("Error: {message}"),
            style,
            link: None,
        }];
        self.messages.push(MessageItem::notice(vec![line]));
    }

    /// Drain any pending agent events into the message view. The
    /// caller calls this on every render tick — the App drains
    /// synchronously, so the TUI never blocks on the agent.
    pub fn drain_agent_events(&mut self) -> bool {
        let mut changed = false;
        let mut drained = 0u64;
        loop {
            let event = match self.event_rx.as_mut() {
                None => break,
                Some(rx) => match rx.try_recv() {
                    Ok(event) => event,
                    Err(mpsc::error::TryRecvError::Empty) => break,
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        // The agent is gone, so no turn can still be running
                        // however the task ended. `TurnState::end` is
                        // idempotent, so this only covers the case where the
                        // task itself never got to run its own write.
                        self.turn_state.end();
                        self.event_rx = None;
                        changed = true;
                        break;
                    }
                },
            };
            changed = true;
            drained += 1;
            self.apply_event(event);
        }
        if drained > 0 {
            self.frame_perf.record_events(drained);
        }
        changed
    }

    /// Apply one [`AgentEvent`] to the message view and status bar.
    ///
    /// [`App::drain_agent_events`] funnels every queued event through this;
    /// it is public so a driver (or a test) can inject a synthetic event —
    /// the faux provider only streams text, so a thinking or tool event has
    /// no other way in (the render loop itself goes through
    /// [`App::drain_agent_events`]).
    pub fn apply_agent_event(&mut self, event: AgentEvent) {
        self.apply_event(event);
    }

    /// Register a handler that sees every event this App drains, in
    /// addition to the App's own view of it.
    ///
    /// The driver uses this to persist the transcript: `MessageEnd`
    /// carries the complete `AssistantMessage` (its `stopReason` and
    /// `usage` included), and nothing the App keeps afterwards can
    /// reproduce it. Handlers run in registration order on the drain
    /// path, so a slow handler delays the frame — a session write is a
    /// few microseconds of SQLite, which is why registering one here is
    /// cheaper than re-deriving the message from the agent's log.
    pub fn add_event_handler(&mut self, handler: Box<dyn AgentEventHandler>) {
        self.event_router.push(handler);
    }

    /// Fan a session-layer [`AgentEvent`] out to the registered handlers.
    ///
    /// The agent loop owns most events, but not all of them: the session
    /// layer brackets work that happens *between* turns — a compaction
    /// runs with no turn in flight, so no `AgentEvent` ever describes it.
    /// Routing those through the same router means a handler registered
    /// once sees the whole session rather than only the turns, and the
    /// events cannot drift apart from the ones the loop emits.
    ///
    /// Deliberately does not touch the message view: a session event has
    /// no rendering of its own, and inventing one here would put a second,
    /// differently-shaped compaction indicator in the transcript.
    pub fn dispatch_session_event(&mut self, event: AgentEvent) {
        self.track_compaction(&event);
        self.event_router.dispatch(&event);
    }

    /// Track the `compaction_start` / `compaction_end` bracket so the OSC 9;4
    /// progress indicator also covers compaction outside a running turn
    /// (`/compact`, post-turn auto-compaction), like upstream's busy states.
    fn track_compaction(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::CompactionStart { .. } => self.compacting = true,
            AgentEvent::CompactionEnd { .. } => self.compacting = false,
            _ => {}
        }
    }

    /// Apply a single [`AgentEvent`] to the message view + status bar.
    fn apply_event(&mut self, event: AgentEvent) {
        // Fan out before the App consumes the event: a driver handler
        // needs the whole `MessageEnd` payload, and the match below
        // reduces it to a usage figure.
        self.track_compaction(&event);
        self.event_router.dispatch(&event);
        match event {
            AgentEvent::TurnStart => {}
            AgentEvent::MessageStart { message } => {
                self.tool_call_ids.clear();
                // A new assistant message restarts the stream phases: any
                // thinking row the previous message left would otherwise
                // keep its old clock running into this one.
                self.thinking_started = None;
                // The opening snapshot carries the model and nothing else;
                // a message with no model would render as a blank header,
                // so fall back to the empty string rather than unwrap.
                let model = message.model.clone().unwrap_or_default();
                self.messages.begin_assistant_stream(&model);
            }
            AgentEvent::MessageUpdate(update) => match update {
                AssistantMessageUpdate::TextDelta { delta } => {
                    self.thinking_started = None;
                    self.messages.append_assistant_delta(&delta);
                }
                AssistantMessageUpdate::ThinkingDelta { delta } => {
                    // Each reasoning run gets its own clock: a thinking →
                    // text → thinking stream restarts the row's elapsed
                    // time when thinking resumes.
                    if self.thinking_started.is_none() {
                        self.thinking_started = Some(Instant::now());
                    }
                    self.messages.append_thinking_delta(&delta);
                }
                AssistantMessageUpdate::ToolCallDelta {
                    index,
                    id,
                    name,
                    arguments_delta,
                } => {
                    // The model has left its reasoning phase and is
                    // emitting tool arguments.
                    self.thinking_started = None;
                    // The first delta for a call carries the provider id;
                    // the rest only carry argument fragments. Remember the
                    // id by index so every fragment lands in one block.
                    let call_id = match id {
                        Some(id) => {
                            self.tool_call_ids.insert(index, id.clone());
                            id
                        }
                        None => self
                            .tool_call_ids
                            .get(&index)
                            .cloned()
                            .unwrap_or_else(|| format!("tool-{index}")),
                    };
                    self.messages.begin_tool_stream(&call_id, name.as_deref());
                    if let Some(delta) = arguments_delta {
                        self.messages.append_tool_stream_args(&call_id, &delta);
                    }
                }
            },
            AgentEvent::MessageEnd { message } => {
                self.messages.end_assistant_stream();
                // Tool execution events that follow carry their own call id,
                // so the index map has done its job and can be dropped.
                self.tool_call_ids.clear();
                // Cumulative session totals plus the latest turn's context
                // size, which drives the footer's context gauge.
                let usage = message.usage;
                self.status_data.add_usage(&usage);
                let context_used = if usage.total > 0 {
                    usage.total
                } else {
                    usage.input + usage.output + usage.cache_read + usage.cache_write
                };
                self.status_data.set_context_used(context_used);
            }
            // Calls a tool made through `ctx.executeTool()` (upstream
            // `parentToolCallId`) render inside their parent's block.
            AgentEvent::ToolExecutionStart {
                parent_tool_call_id: Some(_),
                ..
            }
            | AgentEvent::ToolExecutionUpdate {
                parent_tool_call_id: Some(_),
                ..
            }
            | AgentEvent::ToolExecutionEnd {
                parent_tool_call_id: Some(_),
                ..
            } => {}
            AgentEvent::ToolExecutionStart { call, .. } => {
                // Execution outranks a thinking row that never saw a
                // text/tool-call delta (a provider that streams tools
                // straight out of reasoning).
                self.thinking_started = None;
                self.running_tool = Some((tool_strip_label(&call), Instant::now()));
                if let Some(renderer) = self.tool_block_renderer.as_mut() {
                    renderer.begin_tool(&call);
                }
                let args = if call.arguments.is_null() {
                    String::new()
                } else {
                    call.arguments.to_string()
                };
                self.messages
                    .start_tool_execution(&call.id, &call.name, &args);
            }
            AgentEvent::ToolExecutionUpdate {
                tool_call_id: _,
                tool_name: _,
                delta,
                ..
            } => {
                self.messages.append_assistant_delta(&delta);
            }
            AgentEvent::ToolExecutionEnd {
                result,
                tool_name: _,
                duration_ms,
                ..
            } => {
                self.running_tool = None;
                let is_error = result.is_error;
                let body = match result.content.as_ref() {
                    Content::Text(t) => t.text.clone(),
                    _ => "(binary result)".to_string(),
                };
                // Let the driver's renderer style the block against the
                // viewport we last painted at. Before the first render there
                // is no width, so fall back to a sane 80 columns.
                let width = {
                    let w = self.viewport.viewport_width.load(Ordering::Relaxed);
                    if w == 0 {
                        80
                    } else {
                        w
                    }
                };
                let styled = self
                    .tool_block_renderer
                    .as_mut()
                    .and_then(|renderer| renderer.finish_tool(&result, width));
                // Read the name *before* the finish retires the stream entry.
                let tool_name = self
                    .messages
                    .tool_stream_name(&result.tool_call_id)
                    .unwrap_or_default();
                self.messages.finish_tool_execution_with_lines(
                    &result.tool_call_id,
                    duration_ms,
                    &body,
                    is_error,
                    styled,
                );
                // Hand the result to a driver that renders asynchronously
                // (the extension `renderResult` path). The App's own block is
                // already painted above, so a driver with no such renderer
                // never reads this.
                self.finished_tool_results.push(FinishedToolResult {
                    tool_call_id: result.tool_call_id.clone(),
                    tool_name,
                    result: result.clone(),
                    duration_ms,
                });
            }
            AgentEvent::TurnEnd {
                message,
                tool_results,
            } => {
                // The turn's phases are over; the strip must not keep a row
                // the next turn's events never clear (a turn can end on a
                // tool result with no trailing message deltas).
                self.thinking_started = None;
                self.running_tool = None;
                if message.stop_reason == pi_protocol::StopReason::Error {
                    self.pending_error = Some("provider returned an error".into());
                }
                // A turn that ended abnormally gets its tail row (`⏹ aborted`
                // and friends) on the assistant block it belongs to.
                self.messages
                    .set_last_assistant_stop_reason(message.stop_reason);
                self.last_turn_usage = Some(TurnUsage {
                    usage: message.usage,
                    stop_reason: message.stop_reason,
                    trailing: tool_results,
                });
            }
            // The App renders the prompts it submitted itself; the only
            // user messages it learns about here are the mid-run ones it
            // handed to the agent's live queue.
            AgentEvent::UserMessage(message) => self.note_agent_user_message(&message),
            // The tool result already rendered by `ToolExecutionEnd`; this
            // event exists so a *headless* consumer can bracket every
            // message role, and re-rendering here would duplicate the block.
            AgentEvent::ToolResultMessage(_) => {}
            // Run brackets. The TUI renders turn/message state, not the run
            // boundary itself, so these need no UI work — but the extension
            // fan-out hook (if installed) still sees them.
            AgentEvent::AgentStart | AgentEvent::AgentEnd { .. } => {}
            AgentEvent::AgentSettled => {}
            // Session-layer events. The TUI owns the transcript the TUI
            // writes, so it already reflects these by the time they arrive;
            // rendering them again would duplicate the rows. They exist for
            // headless consumers and the extension fan-out below.
            AgentEvent::QueueUpdate { .. }
            | AgentEvent::CompactionStart { .. }
            | AgentEvent::EntryAppended { .. }
            | AgentEvent::SessionInfoChanged { .. }
            | AgentEvent::AutoRetryStart { .. }
            | AgentEvent::AutoRetryEnd { .. }
            | AgentEvent::SummarizationRetryScheduled { .. }
            | AgentEvent::SummarizationRetryAttemptStart { .. }
            | AgentEvent::SummarizationRetryFinished
            | AgentEvent::BashExecutionUpdate { .. }
            | AgentEvent::ThinkingLevelChanged { .. } => {}
            // A compaction that ran inside the run (pre-request, overflow
            // recovery, threshold) shrank the context: the meter's last
            // reading no longer describes it.
            AgentEvent::CompactionEnd {
                result: Some(_), ..
            } => {
                self.status_data.clear_context_used();
                self.info("context compacted");
            }
            AgentEvent::CompactionEnd { .. } => {}
            AgentEvent::Error(message) => {
                // A surfaced error ends the phases even when no TurnEnd
                // follows, so a failed turn cannot leave a stale row.
                self.thinking_started = None;
                self.running_tool = None;
                self.push_error_block(&message);
                self.pending_error = Some(message);
            }
        }
    }
}

/// The tool strip's label for an executing call: the tool name plus a
/// one-line preview of its primary string argument (`bash ls -la`),
/// truncated so a long argument cannot push the elapsed tail off a
/// narrow terminal.
fn tool_strip_label(call: &ToolCall) -> String {
    const MAX_PREVIEW_CHARS: usize = 32;
    let preview = match &call.arguments {
        serde_json::Value::String(s) => Some(s.as_str()),
        serde_json::Value::Object(map) => map.values().find_map(|v| v.as_str()),
        _ => None,
    }
    .unwrap_or_default();
    let first_line = preview.lines().next().unwrap_or_default();
    let mut chars = first_line.chars();
    let mut preview_line: String = (&mut chars).take(MAX_PREVIEW_CHARS).collect();
    if chars.next().is_some() {
        preview_line.push('…');
    }
    if preview_line.is_empty() {
        call.name.clone()
    } else {
        format!("{} {preview_line}", call.name)
    }
}

// =====================================================================
// Public extension subscription surface (additive — does not touch the
// existing App::apply_event pipeline). See module-level docs above.
// =====================================================================

/// Typed subscription hooks for [`AgentEvent`] callbacks.
///
/// Extensions and overlays implement this trait to receive callbacks for
/// each stage of a turn without holding an `&mut App`. Every method has
/// a no-op default so consumers override only what they need.
///
/// The trait is **object-safe** — handlers are stored as
/// `Box<dyn AgentEventHandler>` inside [`AgentEventRouter`].
pub trait AgentEventHandler: Send {
    /// A user message was enqueued at the start of a turn.
    fn on_user_message(&mut self, _msg: &Message) {}
    /// A new assistant message started streaming. `model` is the
    /// provider-issued identifier.
    fn on_assistant_start(&mut self, _model: &str) {}
    /// Incremental assistant text delta.
    fn on_assistant_delta(&mut self, _delta: &str) {}
    /// Incremental assistant thinking delta.
    fn on_thinking_delta(&mut self, _delta: &str) {}
    /// A tool call started executing.
    fn on_tool_call(&mut self, _call: &ToolCall) {}
    /// Incremental tool execution update (partial stdout/stderr).
    fn on_tool_update(&mut self, _tool_call_id: &str, _delta: &str) {}
    /// A tool call finished. `duration_ms` is the wall-clock duration.
    fn on_tool_result(&mut self, _result: &ToolResult, _duration_ms: u64) {}
    /// The assistant message finished streaming.
    fn on_assistant_end(&mut self, _usage: &Usage) {}
    /// The assistant message finished streaming, in full.
    ///
    /// Distinct from [`Self::on_assistant_end`], which sees only the usage
    /// the status bar needs. A session writer needs the whole message:
    /// `stopReason` and `usage` are not recoverable from the agent's
    /// `Message` log, because `pi_protocol::Message` carries content and
    /// model and nothing else. Reconstructing an `AssistantMessage` from
    /// that log would write a transcript whose every turn claims
    /// `stopReason: "stop"` and zero tokens, which is worse than not
    /// writing one — a resumed session would report a cost of nothing.
    fn on_assistant_message(&mut self, _message: &AssistantMessage) {}
    /// A turn finished. `tool_results` is the list of tool-result
    /// messages produced during the turn.
    fn on_turn_end(
        &mut self,
        _usage: &Usage,
        _stop_reason: &StopReason,
        _tool_results: &[Message],
    ) {
    }
    /// A new turn began.
    fn on_turn_start(&mut self) {}
    /// An agent run started (one per `Agent::prompt` call).
    fn on_agent_start(&mut self) {}
    /// An agent run finished.
    fn on_agent_end(&mut self, _messages: &[Message]) {}
    /// A compaction finished.
    ///
    /// `entry` is the `compaction` entry the session layer appended, or
    /// `None` when the compaction failed and nothing was written. The
    /// distinction matters to a writer: an aborted compaction left no
    /// trace in the transcript, and appending a placeholder for it would
    /// put an entry in the tree that no `/tree` navigation can explain.
    fn on_compaction_end(&mut self, _entry: Option<&SessionEntry>) {}
    /// Agent surface error.
    fn on_error(&mut self, _message: &str) {}
}

/// Fans [`AgentEvent`]s out to a list of [`AgentEventHandler`]
/// subscribers.
///
/// The router owns no state of its own — every `dispatch` call iterates
/// the handler list and forwards the relevant sub-event. The existing
/// [`App::apply_event`] pipeline is untouched; consumers who want the
/// router's events call `router.dispatch(&event)` alongside the drain.
pub struct AgentEventRouter {
    handlers: Vec<Box<dyn AgentEventHandler>>,
}

impl Default for AgentEventRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentEventRouter {
    /// Construct an empty router.
    pub fn new() -> Self {
        Self {
            handlers: Vec::new(),
        }
    }

    /// Append a handler to the fan-out list.
    pub fn push(&mut self, handler: Box<dyn AgentEventHandler>) {
        self.handlers.push(handler);
    }

    /// Number of registered handlers.
    pub fn len(&self) -> usize {
        self.handlers.len()
    }

    /// True when no handlers are registered.
    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty()
    }

    /// Forward one [`AgentEvent`] to every registered handler.
    ///
    /// Handlers run sequentially in registration order. A handler panics
    /// propagate (we do not swallow them) — extension authors should
    /// keep callbacks total.
    pub fn dispatch(&mut self, event: &AgentEvent) {
        for handler in &mut self.handlers {
            Self::forward(event, handler.as_mut());
        }
    }

    fn forward(event: &AgentEvent, h: &mut dyn AgentEventHandler) {
        match event {
            AgentEvent::UserMessage(msg) => h.on_user_message(msg),
            AgentEvent::MessageStart { message } => {
                let model = message.model.clone().unwrap_or_default();
                h.on_assistant_start(&model)
            }
            AgentEvent::MessageUpdate(AssistantMessageUpdate::TextDelta { delta }) => {
                h.on_assistant_delta(delta)
            }
            AgentEvent::MessageUpdate(AssistantMessageUpdate::ThinkingDelta { delta }) => {
                h.on_thinking_delta(delta)
            }
            AgentEvent::MessageUpdate(AssistantMessageUpdate::ToolCallDelta { .. }) => {
                // Tool-call deltas carry argument fragments; the router
                // does not forward them — extensions receive the
                // structured ToolCall via `on_tool_call` instead.
            }
            AgentEvent::MessageEnd { message } => {
                h.on_assistant_end(&message.usage);
                h.on_assistant_message(message);
            }
            AgentEvent::ToolExecutionStart {
                parent_tool_call_id: Some(_),
                ..
            }
            | AgentEvent::ToolExecutionUpdate {
                parent_tool_call_id: Some(_),
                ..
            }
            | AgentEvent::ToolExecutionEnd {
                parent_tool_call_id: Some(_),
                ..
            } => {}
            AgentEvent::ToolExecutionStart { call, .. } => h.on_tool_call(call),
            AgentEvent::ToolExecutionUpdate {
                tool_call_id,
                tool_name: _,
                delta,
                ..
            } => h.on_tool_update(tool_call_id, delta),
            AgentEvent::ToolExecutionEnd {
                result,
                tool_name: _,
                duration_ms,
                ..
            } => h.on_tool_result(result, *duration_ms),
            AgentEvent::TurnStart => h.on_turn_start(),
            AgentEvent::TurnEnd {
                message,
                tool_results,
            } => h.on_turn_end(&message.usage, &message.stop_reason, tool_results),
            AgentEvent::AgentStart => h.on_agent_start(),
            AgentEvent::AgentEnd { messages } => h.on_agent_end(messages),
            // The router trait has no settled / tool-result hook: the TUI
            // drives its own idle state from `TurnEnd`, and the tool result
            // already reached the view through `on_tool_result`.
            AgentEvent::AgentSettled | AgentEvent::ToolResultMessage(_) => {}
            // A compaction carries the entry it appended, which is what
            // a transcript writer needs in order to record it. The start
            // is a pure bracket: nothing has been written yet, so it has
            // nothing to hand on.
            AgentEvent::CompactionEnd { result, .. } => h.on_compaction_end(result.as_ref()),
            // The router trait is message-shaped: it has no hook for a
            // queue or a session rename, and adding one for events the
            // TUI does not render would widen the public trait surface
            // for no consumer. They are dropped here, like `AgentSettled`.
            AgentEvent::QueueUpdate { .. }
            | AgentEvent::CompactionStart { .. }
            | AgentEvent::EntryAppended { .. }
            | AgentEvent::SessionInfoChanged { .. }
            | AgentEvent::AutoRetryStart { .. }
            | AgentEvent::AutoRetryEnd { .. }
            | AgentEvent::SummarizationRetryScheduled { .. }
            | AgentEvent::SummarizationRetryAttemptStart { .. }
            | AgentEvent::SummarizationRetryFinished
            | AgentEvent::BashExecutionUpdate { .. }
            | AgentEvent::ThinkingLevelChanged { .. } => {}
            AgentEvent::Error(msg) => h.on_error(msg),
        }
    }
}

/// Factory helper — returns an empty router.
///
/// Equivalent to `AgentEventRouter::new()` but kept as a named
/// constructor so future presets (e.g. a "logger" handler preinstalled)
/// can be added without breaking callers.
pub fn default_router() -> AgentEventRouter {
    AgentEventRouter::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Records every callback it sees for later assertion.
    struct Recorder {
        log: Arc<Mutex<Vec<String>>>,
    }
    impl Recorder {
        fn new(log: Arc<Mutex<Vec<String>>>) -> Self {
            Self { log }
        }
        fn push(&self, line: String) {
            self.log.lock().unwrap().push(line);
        }
    }
    impl AgentEventHandler for Recorder {
        fn on_assistant_start(&mut self, model: &str) {
            self.push(format!("assistant_start:{model}"));
        }
        fn on_assistant_delta(&mut self, delta: &str) {
            self.push(format!("assistant_delta:{delta}"));
        }
        fn on_thinking_delta(&mut self, delta: &str) {
            self.push(format!("thinking_delta:{delta}"));
        }
        fn on_tool_call(&mut self, call: &ToolCall) {
            self.push(format!("tool_call:{}", call.name));
        }
        fn on_tool_result(&mut self, result: &ToolResult, duration_ms: u64) {
            self.push(format!("tool_result:{}:{duration_ms}", result.tool_call_id));
        }
        fn on_assistant_end(&mut self, usage: &Usage) {
            self.push(format!("assistant_end:{}", usage.input + usage.output));
        }
        fn on_turn_end(
            &mut self,
            usage: &Usage,
            stop_reason: &StopReason,
            _tool_results: &[Message],
        ) {
            self.push(format!(
                "turn_end:{}:{:?}",
                usage.input + usage.output,
                stop_reason
            ));
        }
        fn on_agent_start(&mut self) {
            self.push("agent_start".into());
        }
        fn on_agent_end(&mut self, _messages: &[Message]) {
            self.push("agent_end".into());
        }
        fn on_error(&mut self, msg: &str) {
            self.push(format!("error:{msg}"));
        }
    }

    fn text_delta(delta: &str) -> AssistantMessageUpdate {
        AssistantMessageUpdate::TextDelta {
            delta: delta.into(),
        }
    }

    fn thinking_delta(delta: &str) -> AssistantMessageUpdate {
        AssistantMessageUpdate::ThinkingDelta {
            delta: delta.into(),
        }
    }

    #[test]
    fn empty_router_drops_silently() {
        let mut router = default_router();
        assert!(router.is_empty());
        router.dispatch(&AgentEvent::TurnStart);
        router.dispatch(&AgentEvent::Error("boom".into()));
        assert_eq!(router.len(), 0);
    }

    #[test]
    fn single_handler_records_each_event() {
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let mut router = default_router();
        router.push(Box::new(Recorder::new(log.clone())));

        router.dispatch(&AgentEvent::AgentStart);
        router.dispatch(&AgentEvent::MessageStart {
            message: pi_protocol::Message {
                role: pi_protocol::Role::Assistant,
                content: Vec::new(),
                model: Some("test-model".into()),
            },
        });
        router.dispatch(&AgentEvent::MessageUpdate(text_delta("hi")));
        router.dispatch(&AgentEvent::MessageUpdate(thinking_delta("plan?")));
        router.dispatch(&AgentEvent::ToolExecutionEnd {
            parent_tool_call_id: None,
            tool_name: "bash".into(),
            result: ToolResult {
                tool_call_id: "c1".into(),
                content: Box::new(Content::text("done")),
                is_error: false,
                details: None,
                added_tool_names: None,
                images: Vec::new(),
            },
            duration_ms: 42,
        });
        router.dispatch(&AgentEvent::Error("oops".into()));

        let captured = log.lock().unwrap().clone();
        assert_eq!(
            captured,
            vec![
                "agent_start".to_string(),
                "assistant_start:test-model".to_string(),
                "assistant_delta:hi".to_string(),
                "thinking_delta:plan?".to_string(),
                "tool_result:c1:42".to_string(),
                "error:oops".to_string(),
            ]
        );
    }

    #[test]
    fn multiple_handlers_each_receive_event() {
        let log_a = Arc::new(Mutex::new(Vec::<String>::new()));
        let log_b = Arc::new(Mutex::new(Vec::<String>::new()));
        let mut router = default_router();
        router.push(Box::new(Recorder::new(log_a.clone())));
        router.push(Box::new(Recorder::new(log_b.clone())));

        router.dispatch(&AgentEvent::MessageStart {
            message: pi_protocol::Message {
                role: pi_protocol::Role::Assistant,
                content: Vec::new(),
                model: Some("shared".into()),
            },
        });

        assert_eq!(
            log_a.lock().unwrap().clone(),
            vec!["assistant_start:shared".to_string()]
        );
        assert_eq!(
            log_b.lock().unwrap().clone(),
            vec!["assistant_start:shared".to_string()]
        );
        assert_eq!(router.len(), 2);
    }

    #[test]
    fn tool_call_dispatch_forwards_structured_call() {
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let mut router = default_router();
        router.push(Box::new(Recorder::new(log.clone())));

        router.dispatch(&AgentEvent::ToolExecutionStart {
            parent_tool_call_id: None,
            call: ToolCall {
                id: "call-1".into(),
                name: "bash".into(),
                arguments: serde_json::json!({"cmd": "ls"}),
            },
        });

        assert_eq!(
            log.lock().unwrap().clone(),
            vec!["tool_call:bash".to_string()]
        );
    }

    #[test]
    fn default_noop_handlers_are_zero_cost_to_skip() {
        // A handler that only overrides on_error must not receive any
        // other callback.
        struct OnlyError {
            log: Arc<Mutex<Vec<String>>>,
        }
        impl AgentEventHandler for OnlyError {
            fn on_error(&mut self, msg: &str) {
                self.log.lock().unwrap().push(format!("error:{msg}"));
            }
        }

        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let mut router = default_router();
        router.push(Box::new(OnlyError { log: log.clone() }));

        router.dispatch(&AgentEvent::TurnStart);
        router.dispatch(&AgentEvent::MessageUpdate(text_delta("ignored")));
        router.dispatch(&AgentEvent::Error("captured".into()));

        assert_eq!(
            log.lock().unwrap().clone(),
            vec!["error:captured".to_string()]
        );
    }

    #[test]
    fn tool_strip_label_previews_the_first_argument_line() {
        let multiline = ToolCall {
            id: "c".into(),
            name: "bash".into(),
            arguments: serde_json::json!({"cmd": "ls -la\nsecond line"}),
        };
        assert_eq!(tool_strip_label(&multiline), "bash ls -la");

        let bare = ToolCall {
            id: "c".into(),
            name: "list".into(),
            arguments: serde_json::json!({}),
        };
        assert_eq!(tool_strip_label(&bare), "list");
    }

    #[test]
    fn tool_strip_label_truncates_long_arguments() {
        let long = ToolCall {
            id: "c".into(),
            name: "write".into(),
            arguments: serde_json::json!({"content": "a".repeat(80)}),
        };
        let label = tool_strip_label(&long);
        assert!(label.starts_with("write "), "got {label:?}");
        assert!(label.ends_with('…'), "got {label:?}");
        assert!(
            label.chars().count() <= "write ".chars().count() + 33,
            "got {label:?}"
        );
    }
}
