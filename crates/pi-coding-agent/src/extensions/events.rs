//! Agent-event → extension-event mapping.
//!
//! The agent loop emits [`AgentEvent`]s to its subscribers; extensions
//! subscribe to the *upstream* event names (`turn_start`,
//! `tool_execution_start`, …). This module owns the translation so both
//! the interactive fan-out
//! ([`interactive`](crate::interactive)) and the tests share one table
//! instead of re-deriving it at each call site.
//!
//! ## Fidelity rules
//!
//! * One agent event may map to **several** extension events. A tool call
//!   is delivered as both the Rust-native `tool_call` and upstream's
//!   `tool_execution_start`; a user message is delivered as
//!   `user_message` *and* upstream's `input`.
//! * An event with no upstream counterpart maps to nothing rather than to
//!   an invented name. `AgentEvent::Error` is the only such case: upstream
//!   has no agent-level error event, so the runtime reports it through the
//!   TUI banner only.
//! * `turn_index` is tracked here because [`AgentEvent::TurnStart`] does
//!   not carry one; upstream's `turnIndex` is zero-based and counts turns
//!   within the process, which matches what a plugin sees upstream.

use std::collections::HashMap;

use pi_agent_core::{AgentEvent, AssistantMessageUpdate};
use pi_protocol::{Content, ExtensionEvent, Message, Role};

/// Stateful translator from [`AgentEvent`] to [`ExtensionEvent`].
///
/// The state is the turn counter plus the tool calls currently in flight
/// (needed because the agent's `ToolExecutionEnd` / `ToolExecutionUpdate`
/// carry the call id but not the tool name or arguments that upstream's
/// payloads include).
#[derive(Debug, Default)]
pub struct ExtensionEventMapper {
    turn_index: usize,
    active_tools: HashMap<String, (String, serde_json::Value)>,
    /// The assistant message currently streaming (text / thinking folded so
    /// far), carried on `message_update.message`.
    partial: Option<Message>,
}

impl ExtensionEventMapper {
    /// Fresh mapper with a zeroed turn counter.
    pub fn new() -> Self {
        Self::default()
    }

    /// Zero-based index of the turn being mapped.
    pub fn turn_index(&self) -> usize {
        self.turn_index
    }

    /// Translate one agent event.
    ///
    /// The `now_ms` argument supplies the timestamp for `turn_start`;
    /// callers pass wall-clock milliseconds so the mapper stays free of
    /// clock dependencies in tests.
    pub fn map(&mut self, event: &AgentEvent, now_ms: i64) -> Vec<ExtensionEvent> {
        match event {
            AgentEvent::AgentStart => {
                // Upstream resets `turnIndex` on every `agent_start`.
                self.turn_index = 0;
                self.partial = None;
                vec![ExtensionEvent::AgentStart]
            }
            AgentEvent::AgentEnd { messages } => vec![ExtensionEvent::AgentEnd {
                messages: messages.clone(),
            }],
            AgentEvent::TurnStart => {
                let turn_index = self.turn_index;
                self.turn_index = self.turn_index.saturating_add(1);
                vec![ExtensionEvent::TurnStart {
                    turn_index,
                    timestamp: now_ms,
                }]
            }
            AgentEvent::MessageStart { message } => {
                self.partial = Some(message.clone());
                vec![ExtensionEvent::MessageStart {
                    message: message.clone(),
                }]
            }
            AgentEvent::MessageUpdate(update) => {
                if let Some(partial) = self.partial.as_mut() {
                    fold_update(partial, update);
                }
                vec![ExtensionEvent::MessageUpdate {
                    message: self.partial.clone(),
                    assistant_message_event: assistant_message_event_json(update),
                }]
            }
            // `message_end` is delivered by the loop itself
            // ([`LifecycleHooks::message_end`](pi_agent_core::LifecycleHooks)):
            // a handler may replace the message, so the dispatch has to be
            // awaited before the message is final. Mapping it here too would
            // deliver it twice.
            AgentEvent::MessageEnd { .. } => {
                self.partial = None;
                Vec::new()
            }
            AgentEvent::ToolExecutionStart {
                call,
                parent_tool_call_id,
            } => {
                self.active_tools
                    .insert(call.id.clone(), (call.name.clone(), call.arguments.clone()));
                // `tool_call` is **not** mapped here: it is a hook, fired by
                // the tool executor *before* the tool runs so a handler can
                // block it (LUM-1330, `extensions::hook`). Mapping it off
                // this fan-out too would deliver it a second time, after the
                // decision had already been made.
                vec![ExtensionEvent::ToolExecutionStart {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    args: call.arguments.clone(),
                    parent_tool_call_id: parent_tool_call_id.clone(),
                }]
            }
            AgentEvent::ToolExecutionUpdate {
                tool_call_id,
                tool_name,
                delta,
                parent_tool_call_id,
            } => {
                // The event carries the tool name; `active_tools` is only
                // consulted for the arguments, which no event field repeats.
                let args = self
                    .active_tools
                    .get(tool_call_id)
                    .map(|(_, args)| args.clone())
                    .unwrap_or(serde_json::Value::Null);
                vec![ExtensionEvent::ToolExecutionUpdate {
                    tool_call_id: tool_call_id.clone(),
                    tool_name: tool_name.clone(),
                    args,
                    partial_result: delta.clone(),
                    parent_tool_call_id: parent_tool_call_id.clone(),
                }]
            }
            AgentEvent::ToolExecutionEnd {
                result,
                tool_name,
                duration_ms,
                parent_tool_call_id,
            } => {
                // Drop the bookkeeping entry; the name now rides on the
                // event itself.
                self.active_tools.remove(&result.tool_call_id);
                // `tool_result` is a hook too (LUM-1330): it is fired by the
                // executor *after* the tool runs, and a handler may replace
                // the content / `isError` before the model sees it.
                vec![ExtensionEvent::ToolExecutionEnd {
                    tool_call_id: result.tool_call_id.clone(),
                    tool_name: tool_name.clone(),
                    result: result.clone(),
                    is_error: result.is_error,
                    duration_ms: Some(*duration_ms),
                    parent_tool_call_id: parent_tool_call_id.clone(),
                }]
            }
            // `turn_end` is a boundary hook (handlers return `{ entries,
            // continue }`), so the loop delivers it through
            // [`LifecycleHooks::turn_end`](pi_agent_core::LifecycleHooks).
            AgentEvent::TurnEnd { .. } => Vec::new(),
            // Only `user_message`. `input` used to be emitted here too, but
            // upstream fires it *before* the agent processes the prompt
            // (`agent-session.ts:1195`, inside `prompt()`) so a handler can
            // rewrite or drop the text; by the time `AgentEvent::UserMessage`
            // exists the message is already in the transcript, and a
            // post-hoc `input` can only ever be a notification. It is now
            // dispatched from the submit path — see
            // `interactive::dispatch_input_event`.
            AgentEvent::UserMessage(message) => vec![ExtensionEvent::UserMessage {
                message: message.clone(),
            }],
            // Upstream extensions get `agent_settled`
            // (`core/extensions/types.ts:1285`) and this is the only place
            // it can come from: the hook edge exists, but it fires without a
            // payload and the fan-out is what carries the event name.
            // Delivered by `LifecycleHooks::agent_settled_with`, which knows
            // whether the run was aborted; mapping it here too delivered it
            // twice.
            AgentEvent::AgentSettled => Vec::new(),
            // The tool result already reaches a handler as
            // `tool_execution_end`, and the `message_start` / `message_end`
            // bracket upstream puts around it is not part of the extension
            // event union — emitting a port-only name here would give a
            // handler a `type` no upstream handler can match.
            AgentEvent::ToolResultMessage(_) => Vec::new(),
            // Upstream has no agent-level error event; the TUI banner is the
            // only surface for it (see the module docs).
            AgentEvent::Error(_) => Vec::new(),
            // A rename is published to extensions upstream
            // (`core/extensions/types.ts:1260`) with the same `name` field,
            // including the `undefined` spelling for "cleared".
            AgentEvent::SessionInfoChanged { name } => {
                vec![ExtensionEvent::SessionInfoChanged { name: name.clone() }]
            }
            // The remaining session-layer events are interactive-only
            // upstream — `queue_update`, `compaction_start` /
            // `compaction_end`, `entry_appended` and
            // `thinking_level_changed` are in `AgentSessionEvent` but have
            // no `on(...)` entry in the extension API. A handler
            // registered for one would never fire upstream either, so
            // delivering it here would advertise a subscription that does
            // not work. Compaction and thinking-level changes reach
            // extensions as `session_compact` / `thinking_level_select`.
            AgentEvent::QueueUpdate { .. }
            | AgentEvent::CompactionStart { .. }
            | AgentEvent::CompactionEnd { .. }
            | AgentEvent::EntryAppended { .. }
            | AgentEvent::AutoRetryStart { .. }
            | AgentEvent::AutoRetryEnd { .. }
            | AgentEvent::SummarizationRetryScheduled { .. }
            | AgentEvent::SummarizationRetryAttemptStart { .. }
            | AgentEvent::SummarizationRetryFinished
            | AgentEvent::BashExecutionUpdate { .. }
            | AgentEvent::ThinkingLevelChanged { .. } => Vec::new(),
        }
    }
}

/// Fold one streaming delta into the in-progress message.
fn fold_update(message: &mut Message, update: &AssistantMessageUpdate) {
    match update {
        AssistantMessageUpdate::TextDelta { delta } => match message.content.last_mut() {
            Some(Content::Text(text)) => text.text.push_str(delta),
            _ => message.content.push(Content::text(delta.clone())),
        },
        AssistantMessageUpdate::ThinkingDelta { delta } => match message.content.last_mut() {
            Some(Content::Thinking(thinking)) => thinking.thinking.push_str(delta),
            _ => message.content.push(Content::thinking(delta.clone(), None)),
        },
        AssistantMessageUpdate::ToolCallDelta { .. } => {}
    }
}

/// Project an [`AssistantMessage`](pi_protocol::AssistantMessage) onto the
/// generic [`Message`] shape the extension payloads use.
pub(crate) fn assistant_to_message(message: &pi_protocol::AssistantMessage) -> Message {
    Message {
        role: Role::Assistant,
        content: message.content.clone(),
        model: Some(message.model.clone()),
    }
}

/// Render an [`AssistantMessageUpdate`] the way upstream's
/// `AssistantMessageEvent` is shaped: a `type` discriminant plus flat
/// payload fields.
///
/// The Rust type serialises as `{ "kind": "text_delta", "delta": … }`
/// (its own `serde` tag is `kind`), so the only adjustment upstream needs
/// is renaming the discriminant key to `type`.
fn assistant_message_event_json(update: &AssistantMessageUpdate) -> serde_json::Value {
    let mut value = serde_json::to_value(update).unwrap_or(serde_json::Value::Null);
    if let Some(object) = value.as_object_mut() {
        if let Some(kind) = object.remove("kind") {
            object.insert("type".to_string(), kind);
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_protocol::{AssistantMessage, Content, StopReason, ToolCall, ToolResult, Usage};

    fn assistant(text: &str) -> AssistantMessage {
        AssistantMessage {
            model: "faux".into(),
            content: vec![Content::text(text)],
            stop_reason: StopReason::Stop,
            usage: Usage::default(),
            error_message: None,
        }
    }

    fn user(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![Content::text(text)],
            model: None,
        }
    }

    fn call(id: &str, name: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: serde_json::json!({"path": "src/main.rs"}),
        }
    }

    fn result(id: &str) -> ToolResult {
        ToolResult {
            tool_call_id: id.into(),
            content: Box::new(Content::text("ok")),
            is_error: false,
            details: None,
            added_tool_names: None,
            images: Vec::new(),
        }
    }

    #[test]
    fn run_brackets_and_turn_index_are_tracked() {
        let mut mapper = ExtensionEventMapper::new();
        assert_eq!(
            mapper.map(&AgentEvent::AgentStart, 1),
            vec![ExtensionEvent::AgentStart]
        );
        let first = mapper.map(&AgentEvent::TurnStart, 1_700_000_000_000);
        assert_eq!(
            first,
            vec![ExtensionEvent::TurnStart {
                turn_index: 0,
                timestamp: 1_700_000_000_000,
            }]
        );
        let second = mapper.map(&AgentEvent::TurnStart, 1);
        assert_eq!(
            second,
            vec![ExtensionEvent::TurnStart {
                turn_index: 1,
                timestamp: 1,
            }]
        );
        let end = mapper.map(
            &AgentEvent::TurnEnd {
                message: assistant("done"),
                tool_results: vec![user("ignored")],
            },
            1,
        );
        assert!(
            end.is_empty(),
            "turn_end is delivered by LifecycleHooks::turn_end (boundary hook)"
        );
        let stop = mapper.map(&AgentEvent::AgentEnd { messages: vec![] }, 1);
        assert_eq!(
            stop,
            vec![ExtensionEvent::AgentEnd { messages: vec![] }],
            "agent_end closes the run and carries the message log"
        );
    }

    #[test]
    fn user_message_maps_to_user_message_alone() {
        let mut mapper = ExtensionEventMapper::new();
        let mapped = mapper.map(&AgentEvent::UserMessage(user("hello")), 0);
        assert_eq!(mapped.len(), 1, "`input` is pre-hoc; see the arm above");
        assert_eq!(mapped[0].name(), "user_message");
    }

    #[test]
    fn tool_lifecycle_remembers_name_and_args() {
        let mut mapper = ExtensionEventMapper::new();
        let mapped = mapper.map(
            &AgentEvent::ToolExecutionStart {
                parent_tool_call_id: None,
                call: call("t1", "read"),
            },
            0,
        );
        assert_eq!(
            mapped.len(),
            1,
            "only tool_execution_start: tool_call is the executor hook now"
        );
        assert_eq!(mapped[0].name(), "tool_execution_start");
        assert_eq!(
            mapped[0],
            ExtensionEvent::ToolExecutionStart {
                parent_tool_call_id: None,
                tool_call_id: "t1".into(),
                tool_name: "read".into(),
                args: serde_json::json!({"path": "src/main.rs"}),
            }
        );

        let update = mapper.map(
            &AgentEvent::ToolExecutionUpdate {
                parent_tool_call_id: None,
                tool_name: "bash".into(),
                tool_call_id: "t1".into(),
                delta: "half".into(),
            },
            0,
        );
        assert_eq!(
            update,
            vec![ExtensionEvent::ToolExecutionUpdate {
                parent_tool_call_id: None,
                tool_call_id: "t1".into(),
                // Carried through from the event, not re-derived: upstream's
                // `tool_execution_update` names the tool it is updating, and
                // a client matching on the name must see the real one.
                tool_name: "bash".into(),
                args: serde_json::json!({"path": "src/main.rs"}),
                partial_result: "half".into(),
            }]
        );

        let end = mapper.map(
            &AgentEvent::ToolExecutionEnd {
                parent_tool_call_id: None,
                tool_name: "bash".into(),
                result: result("t1"),
                duration_ms: 12,
            },
            0,
        );
        assert_eq!(
            end.len(),
            1,
            "only tool_execution_end: tool_result is a hook"
        );
        assert_eq!(end[0].name(), "tool_execution_end");
        match &end[0] {
            ExtensionEvent::ToolExecutionEnd {
                tool_call_id,
                tool_name,
                is_error,
                ..
            } => {
                assert_eq!(tool_call_id, "t1");
                assert_eq!(tool_name, "bash");
                assert!(!is_error);
            }
            other => panic!("unexpected {other:?}"),
        }
        // The cache is cleared, so a stray update degrades to an empty name
        // instead of leaking the previous call's arguments.
        let stray = mapper.map(
            &AgentEvent::ToolExecutionUpdate {
                parent_tool_call_id: None,
                tool_name: "bash".into(),
                tool_call_id: "t1".into(),
                delta: "late".into(),
            },
            0,
        );
        match &stray[0] {
            ExtensionEvent::ToolExecutionUpdate { tool_name, .. } => assert_eq!(
                tool_name, "bash",
                "the name rides on the event itself, so a stray update keeps it"
            ),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn message_update_uses_upstream_type_key() {
        let mut mapper = ExtensionEventMapper::new();
        let mapped = mapper.map(
            &AgentEvent::MessageUpdate(AssistantMessageUpdate::TextDelta { delta: "hi".into() }),
            0,
        );
        let payload = match &mapped[0] {
            ExtensionEvent::MessageUpdate {
                assistant_message_event,
                ..
            } => assistant_message_event.clone(),
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(payload["type"], "text_delta");
        assert_eq!(payload["delta"], "hi");
        assert!(payload.get("kind").is_none(), "kind is renamed to type");
    }

    #[test]
    fn error_maps_to_nothing() {
        let mut mapper = ExtensionEventMapper::new();
        assert!(mapper.map(&AgentEvent::Error("boom".into()), 0).is_empty());
    }
}
