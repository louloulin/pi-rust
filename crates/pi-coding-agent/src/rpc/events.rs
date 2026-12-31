//! Shared agent-event → JSON serialization for the `json-events` /
//! RPC surfaces.
//!
//! Stage 8 (`print_mode::OutputFormat::JsonEvents`) defined the wire
//! shape for every [`AgentEvent`]; the RPC mode has to emit the *same*
//! objects on stdout (only the envelope differs — print mode writes the
//! bare object per line, RPC wraps it in a JSON-RPC `Notification`).
//! Keeping the translation in one place means the two feeds cannot
//! drift apart.
//!
//! Every event maps to one JSON object with a `type` discriminant
//! (`turn_start`, `message_start`, `message_update`, …). The one
//! exception is [`AgentEvent::ToolExecutionEnd`], which may produce a
//! second `tool_execution_end_details` object when the tool result
//! carries structured details.

//! Shared agent-event → JSON serialization for the `json-events` /
//! RPC surfaces.
//!
//! Both feeds emit the *same* objects on stdout — print mode writes the
//! bare object per line, RPC wraps it in its envelope — so the
//! translation lives in one place and the two cannot drift apart.
//!
//! ## The shape is upstream's
//!
//! Every object matches `JsonAgentSessionEvent` in the TypeScript pi
//! (`packages/coding-agent/src/modes/json-event.ts`, documented in
//! `packages/coding-agent/docs/json.md`). That is the whole point: a
//! script written against `pi --mode json` has to work against this port
//! unchanged. The load-bearing consequences:
//!
//! * field names are upstream's camelCase — `toolCallId`, `toolName`,
//!   `args`, `isError`, `partialResult`;
//! * `message_start` / `message_end` carry the whole message and are
//!   emitted for **every** role, not only assistant messages, so a
//!   consumer can rebuild a transcript from the stream alone;
//! * `message_update` carries a top-level `usage` and a delta-only
//!   `assistantMessageEvent` — upstream strips the cumulative `partial`
//!   snapshot so the stream stays linear in size;
//! * `turn_end` carries the assistant message and the tool results, not a
//!   count of them.
//!
//! `usage` is serialized whole, so upstream's `reasoning`, `cacheWrite1h`
//! and `cost` fields ride along with it; the agent loop prices each turn
//! from the model catalog before the event is emitted.
//!
//! What this port still cannot reproduce: the `queue_update` /
//! `compaction_*` / `entry_appended` session events, which the emitters
//! synthesise rather than derive from an [`AgentEvent`].

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use pi_agent_core::{AgentEvent, AssistantMessageUpdate, SummarizationRetrySource};
use pi_protocol::{AssistantMessage, Content, Message, Role, SessionEntry, Usage};
use serde_json::{json, Value};

use crate::session_store::jsonl;

/// Tool names by `toolCallId`, remembered from the calls this process has
/// seen. A tool-result message carries only the call id, but upstream's
/// `toolResult` message needs `toolName`, and the event that carries the
/// result does not travel with the call that produced it.
fn known_tool_names() -> &'static Mutex<HashMap<String, String>> {
    static NAMES: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    NAMES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Remember the tool names of every call in `content`.
fn note_tool_calls(content: &[Content]) {
    let mut names = known_tool_names().lock().unwrap_or_else(|e| e.into_inner());
    // Ids are provider-unique, so a stale entry is harmless; this only
    // bounds the memory of a very long-lived server.
    if names.len() > 10_000 {
        names.clear();
    }
    for block in content {
        if let Content::ToolCall(call) = block {
            names.insert(call.id.clone(), call.name.clone());
        }
    }
}

/// The tool-name table for wire messages: names seen in this process plus
/// the calls inside `messages`.
pub fn tool_names_for(messages: &[Message]) -> HashMap<String, String> {
    let mut names = known_tool_names()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    names.extend(jsonl::tool_names_of(messages));
    names
}

/// Upstream's `AgentMessage` for one in-memory message (`toolCall`,
/// `toolResult`, `stopReason: "toolUse"`, ...).
pub fn message_to_wire(message: &Message) -> Value {
    jsonl::message_to_wire(
        message,
        &tool_names_for(std::slice::from_ref(message)),
        None,
        None,
    )
}

/// Upstream's `AgentMessage[]` for a whole log.
pub fn messages_to_wire(messages: &[Message]) -> Vec<Value> {
    let names = tool_names_for(messages);
    messages
        .iter()
        .map(|message| jsonl::message_to_wire(message, &names, None, None))
        .collect()
}

/// The upstream session-header line that opens a `--mode json` stream.
///
/// Upstream writes this before any event (`session-manager.ts:933`,
/// documented in `docs/json.md`), and a consumer that keys off it needs
/// the session id and cwd before the first turn arrives.
pub fn session_header(id: &str, timestamp: &str, cwd: &std::path::Path) -> Value {
    json!({
        "type": "session",
        "version": CURRENT_SESSION_VERSION,
        "id": id,
        "timestamp": timestamp,
        "cwd": cwd.to_string_lossy(),
    })
}

/// Upstream's `CURRENT_SESSION_VERSION` (`session-manager.ts:31`).
pub const CURRENT_SESSION_VERSION: u32 = 3;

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

/// Translate one [`AgentEvent`] into the JSON payload(s) the
/// `json-events` feed and the RPC event pump write on stdout.
///
/// `turn` is the 1-based number of the turn the event belongs to.
/// `usage` is the latest cumulative usage the stream has seen, which is
/// what upstream's `message_update` reports at the top level: providers
/// that only report usage at completion leave it zero until the first
/// `message_end`, exactly as upstream documents.
pub fn agent_event_to_json(event: &AgentEvent, turn: u32, usage: Usage) -> Vec<Value> {
    match event {
        AgentEvent::AgentStart => vec![json!({"type": "agent_start"})],
        AgentEvent::AgentEnd { messages } => vec![json!({
            "type": "agent_end",
            "messages": messages_to_wire(messages),
        })],
        // Upstream's "the run is over, send your next command" edge
        // (`agent-session.ts:628`).
        AgentEvent::AgentSettled => vec![json!({"type": "agent_settled"})],
        AgentEvent::TurnStart => vec![json!({"type": "turn_start"})],
        AgentEvent::MessageStart { message } => {
            vec![json!({"type": "message_start", "message": message_to_wire(message)})]
        }
        AgentEvent::MessageUpdate(update) => {
            vec![json!({
                "type": "message_update",
                "usage": usage,
                "assistantMessageEvent": assistant_update_to_json(update),
            })]
        }
        AgentEvent::MessageEnd { message } => {
            note_tool_calls(&message.content);
            vec![json!({
                "type": "message_end",
                "message": assistant_to_wire(message),
            })]
        }
        AgentEvent::ToolExecutionStart {
            call,
            parent_tool_call_id,
        } => {
            note_tool_calls(std::slice::from_ref(&Content::ToolCall(call.clone())));
            vec![with_parent(
                json!({
                    "type": "tool_execution_start",
                    "toolCallId": call.id,
                    "toolName": call.name,
                    "args": call.arguments,
                }),
                parent_tool_call_id,
            )]
        }
        AgentEvent::ToolExecutionUpdate {
            tool_call_id,
            tool_name,
            delta,
            parent_tool_call_id,
        } => {
            vec![with_parent(
                json!({
                    "type": "tool_execution_update",
                    "toolCallId": tool_call_id,
                    "toolName": tool_name,
                    "args": Value::Null,
                    "partialResult": {"content": [{"type": "text", "text": delta}]},
                }),
                parent_tool_call_id,
            )]
        }
        AgentEvent::ToolExecutionEnd {
            result,
            tool_name,
            duration_ms,
            parent_tool_call_id,
        } => {
            vec![with_parent(
                json!({
                    "type": "tool_execution_end",
                    "toolCallId": result.tool_call_id,
                    "toolName": tool_name,
                    "result": jsonl::tool_result_payload(result),
                    "isError": result.is_error,
                    // Not part of upstream's event, but this port measured it
                    // and dropping it would lose a real measurement.
                    "durationMs": duration_ms,
                }),
                parent_tool_call_id,
            )]
        }
        AgentEvent::TurnEnd {
            message,
            tool_results,
        } => {
            note_tool_calls(&message.content);
            let names = known_tool_names()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            vec![json!({
                "type": "turn_end",
                "turn": turn,
                "message": assistant_to_wire(message),
                "toolResults": tool_results
                    .iter()
                    .map(|result| jsonl::message_to_wire(result, &names, None, None))
                    .collect::<Vec<_>>(),
            })]
        }
        // Upstream brackets every message role with the pair
        // (`agent-loop.ts:113-114` for a user prompt, `801-802` for a tool
        // result), so one Rust event becomes two wire objects.
        AgentEvent::UserMessage(message) | AgentEvent::ToolResultMessage(message) => {
            let wire = message_to_wire(message);
            vec![
                json!({"type": "message_start", "message": wire.clone()}),
                json!({"type": "message_end", "message": wire}),
            ]
        }
        AgentEvent::QueueUpdate {
            steering,
            follow_up,
        } => vec![json!({
            "type": "queue_update",
            "steering": steering,
            "followUp": follow_up,
        })],
        AgentEvent::CompactionStart { reason } => vec![json!({
            "type": "compaction_start",
            "reason": reason,
        })],
        AgentEvent::CompactionEnd {
            reason,
            result,
            aborted,
        } => vec![json!({
            "type": "compaction_end",
            "reason": reason,
            "result": result.as_ref().map(compact_result_to_wire),
            "aborted": aborted,
        })],
        // `auto_retry_*`, `summarization_retry_*` and `bash_execution_update`
        // (`agent-session.ts:215-237`). Optional fields are omitted rather
        // than null, as upstream's `JSON.stringify` drops `undefined`.
        AgentEvent::AutoRetryStart {
            attempt,
            max_attempts,
            delay_ms,
            error_message,
        } => vec![json!({
            "type": "auto_retry_start",
            "attempt": attempt,
            "maxAttempts": max_attempts,
            "delayMs": delay_ms,
            "errorMessage": error_message,
        })],
        AgentEvent::AutoRetryEnd {
            success,
            attempt,
            final_error,
        } => {
            let mut object = json!({
                "type": "auto_retry_end",
                "success": success,
                "attempt": attempt,
            });
            if let Some(final_error) = final_error {
                object["finalError"] = json!(final_error);
            }
            vec![object]
        }
        AgentEvent::SummarizationRetryScheduled {
            attempt,
            max_attempts,
            delay_ms,
            error_message,
        } => vec![json!({
            "type": "summarization_retry_scheduled",
            "attempt": attempt,
            "maxAttempts": max_attempts,
            "delayMs": delay_ms,
            "errorMessage": error_message,
        })],
        AgentEvent::SummarizationRetryAttemptStart { source } => vec![match source {
            SummarizationRetrySource::BranchSummary => json!({
                "type": "summarization_retry_attempt_start",
                "source": "branchSummary",
            }),
            SummarizationRetrySource::Compaction(reason) => json!({
                "type": "summarization_retry_attempt_start",
                "source": "compaction",
                "reason": reason,
            }),
        }],
        AgentEvent::SummarizationRetryFinished => {
            vec![json!({"type": "summarization_retry_finished"})]
        }
        AgentEvent::BashExecutionUpdate { id, delta } => {
            let mut object = json!({"type": "bash_execution_update", "delta": delta});
            if let Some(id) = id {
                object["id"] = json!(id);
            }
            vec![object]
        }
        // `entry_appended.entry` is upstream's own SessionEntry object, not
        // this port's flat enum — so it goes through the same translation
        // the on-disk writer uses, rather than a second spelling that could
        // drift from the file a client would later read.
        AgentEvent::EntryAppended { entry } => {
            let mut parent = None;
            vec![json!({
                "type": "entry_appended",
                "entry": crate::session_store::jsonl::to_wire_entry(entry, &mut parent),
            })]
        }
        AgentEvent::SessionInfoChanged { name } => vec![json!({
            "type": "session_info_changed",
            "name": name,
        })],
        AgentEvent::ThinkingLevelChanged { level } => vec![json!({
            "type": "thinking_level_changed",
            "level": level,
        })],
        AgentEvent::Error(message) => vec![json!({"type": "error", "message": message})],
    }
}

/// Render a compaction's summary payload for `compaction_end.result`.
///
/// Upstream's `CompactionResult` is `{ summary, tokensBefore, … }`; the
/// entry the session actually wrote carries the same fields plus the
/// retained tail, so the wire object is projected out of the entry rather
/// than invented.
fn compact_result_to_wire(entry: &SessionEntry) -> Value {
    match entry {
        SessionEntry::Compaction {
            summary,
            tokens_before,
            details,
            ..
        } => json!({
            "summary": summary,
            "tokensBefore": tokens_before,
            "details": details,
        }),
        // Only a compaction entry is ever carried here; anything else is
        // reported as an empty result rather than dropped, so the client
        // still sees that *something* was appended.
        _ => Value::Null,
    }
}

/// Project an [`AssistantMessage`] onto upstream's wire object.
///
/// Upstream has one `AgentMessage` shape with `role` and the assistant
/// extras in the same object; this port keeps the assistant-only fields
/// (`stopReason`, `usage`, `errorMessage`) on a separate type, so the
/// wire object is assembled here rather than by `serde`.
fn assistant_to_wire(message: &AssistantMessage) -> Value {
    jsonl::assistant_to_wire(message, None, None)
}

/// Render one streaming delta in upstream's `AssistantMessageEvent` shape.
///
/// Upstream strips the cumulative `partial` snapshot from every variant
/// (`toJsonEvent`, `json-event.ts:44`), so the payload here is the
/// constant-sized part only and a consumer assembles the message from
/// `contentIndex` + `delta`.
fn assistant_update_to_json(update: &AssistantMessageUpdate) -> Value {
    match update {
        // Upstream reports the index of the *content block* the delta
        // belongs to. This port streams one text block and one thinking
        // block per message, so the index is the block's position: text
        // first, then thinking.
        AssistantMessageUpdate::TextDelta { delta } => json!({
            "type": "text_delta",
            "contentIndex": TEXT_CONTENT_INDEX,
            "delta": delta,
        }),
        AssistantMessageUpdate::ThinkingDelta { delta } => json!({
            "type": "thinking_delta",
            "contentIndex": THINKING_CONTENT_INDEX,
            "delta": delta,
        }),
        AssistantMessageUpdate::ToolCallDelta {
            index,
            id,
            name,
            arguments_delta,
        } => {
            // Upstream splits a tool call into `toolcall_start` (carrying
            // the constant-sized `id` / `toolName`) followed by
            // `toolcall_delta`s. This port reports the id and name only on
            // the first fragment, which is exactly where the split goes.
            let is_first = id.is_some() || name.is_some();
            if is_first {
                json!({
                    "type": "toolcall_start",
                    "contentIndex": index,
                    "id": id.clone().unwrap_or_default(),
                    "toolName": name.clone().unwrap_or_default(),
                    "delta": arguments_delta.clone().unwrap_or_default(),
                })
            } else {
                json!({
                    "type": "toolcall_delta",
                    "contentIndex": index,
                    "delta": arguments_delta.clone().unwrap_or_default(),
                })
            }
        }
    }
}

/// Content-block index of the streamed text block.
const TEXT_CONTENT_INDEX: u32 = 0;
/// Content-block index of the streamed thinking block.
const THINKING_CONTENT_INDEX: u32 = 1;

/// Build the user-message wire object for a prompt the caller submits.
///
/// Exposed so the emitters can bracket a prompt with the same helper the
/// agent's own `UserMessage` event uses, rather than a second spelling of
/// the same shape.
pub fn user_message_to_wire(message: &Message) -> Value {
    debug_assert_eq!(message.role, Role::User);
    message_to_wire(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_agent_core::events::CompactionReason;
    use pi_protocol::{Content, StopReason, ToolCall, ToolResult};

    fn assistant_message(text: &str) -> AssistantMessage {
        AssistantMessage {
            model: "faux-model".into(),
            content: vec![Content::text(text)],
            stop_reason: StopReason::Stop,
            usage: Usage::default(),
            error_message: None,
        }
    }

    fn one(event: &AgentEvent) -> Value {
        let payloads = agent_event_to_json(event, 1, Usage::default());
        assert_eq!(
            payloads.len(),
            1,
            "expected exactly one object: {payloads:?}"
        );
        payloads.into_iter().next().expect("one payload")
    }

    #[test]
    fn turn_start_is_a_bare_object() {
        assert_eq!(one(&AgentEvent::TurnStart), json!({"type": "turn_start"}));
    }

    #[test]
    fn agent_settled_is_emitted_after_the_run_closes() {
        assert_eq!(
            one(&AgentEvent::AgentSettled),
            json!({"type": "agent_settled"})
        );
    }

    #[test]
    fn queue_update_uses_the_upstream_camel_case_field() {
        // `followUp`, not `follow_up` — the one field where upstream's
        // spelling is camelCase inside an otherwise snake_case event type.
        assert_eq!(
            one(&AgentEvent::QueueUpdate {
                steering: Vec::new(),
                follow_up: vec!["run the tests".into()],
            }),
            json!({
                "type": "queue_update",
                "steering": [],
                "followUp": ["run the tests"],
            })
        );
    }

    #[test]
    fn retry_and_bash_update_events_use_upstream_field_names() {
        assert_eq!(
            one(&AgentEvent::AutoRetryStart {
                attempt: 1,
                max_attempts: 3,
                delay_ms: 2000,
                error_message: "overloaded".into(),
            }),
            json!({"type": "auto_retry_start", "attempt": 1, "maxAttempts": 3, "delayMs": 2000, "errorMessage": "overloaded"})
        );
        assert_eq!(
            one(&AgentEvent::AutoRetryEnd {
                success: true,
                attempt: 1,
                final_error: None
            }),
            json!({"type": "auto_retry_end", "success": true, "attempt": 1})
        );
        assert_eq!(
            one(&AgentEvent::AutoRetryEnd {
                success: false,
                attempt: 3,
                final_error: Some("x".into())
            }),
            json!({"type": "auto_retry_end", "success": false, "attempt": 3, "finalError": "x"})
        );
        assert_eq!(
            one(&AgentEvent::SummarizationRetryAttemptStart {
                source: SummarizationRetrySource::Compaction(
                    pi_agent_core::CompactionReason::Overflow
                )
            }),
            json!({"type": "summarization_retry_attempt_start", "source": "compaction", "reason": "overflow"})
        );
        assert_eq!(
            one(&AgentEvent::SummarizationRetryAttemptStart {
                source: SummarizationRetrySource::BranchSummary
            }),
            json!({"type": "summarization_retry_attempt_start", "source": "branchSummary"})
        );
        assert_eq!(
            one(&AgentEvent::SummarizationRetryFinished),
            json!({"type": "summarization_retry_finished"})
        );
        assert_eq!(
            one(&AgentEvent::BashExecutionUpdate {
                id: None,
                delta: "hi".into()
            }),
            json!({"type": "bash_execution_update", "delta": "hi"})
        );
        assert_eq!(
            one(&AgentEvent::BashExecutionUpdate {
                id: Some("7".into()),
                delta: "hi".into()
            }),
            json!({"type": "bash_execution_update", "id": "7", "delta": "hi"})
        );
    }

    #[test]
    fn compaction_start_and_end_bracket_the_work() {
        assert_eq!(
            one(&AgentEvent::CompactionStart {
                reason: CompactionReason::Manual
            }),
            json!({"type": "compaction_start", "reason": "manual"})
        );
        assert_eq!(
            one(&AgentEvent::CompactionStart {
                reason: CompactionReason::Overflow
            }),
            json!({"type": "compaction_start", "reason": "overflow"})
        );
        // An aborted compaction has no result. Reporting an empty object
        // would read as "compacted to nothing", which is a different state.
        assert_eq!(
            one(&AgentEvent::CompactionEnd {
                reason: CompactionReason::Threshold,
                result: None,
                aborted: true,
            }),
            json!({
                "type": "compaction_end",
                "reason": "threshold",
                "result": Value::Null,
                "aborted": true,
            })
        );
    }

    #[test]
    fn compaction_end_carries_the_summary_it_wrote() {
        let entry = SessionEntry::Compaction {
            summary: "earlier turns".into(),
            retained_tail: Vec::new(),
            tokens_before: 90_000,
            usage: None,
            details: Some(json!({"droppedFiles": 2})),
        };
        let payload = one(&AgentEvent::CompactionEnd {
            reason: CompactionReason::Threshold,
            result: Some(entry.clone()),
            aborted: false,
        });
        assert_eq!(payload["aborted"], false);
        assert_eq!(payload["result"]["summary"], "earlier turns");
        assert_eq!(payload["result"]["tokensBefore"], 90_000);
        assert_eq!(payload["result"]["details"]["droppedFiles"], 2);

        // A non-compaction entry cannot describe a compaction; reporting it
        // as a result would be a lie, so the field goes null.
        let payload = one(&AgentEvent::CompactionEnd {
            reason: CompactionReason::Manual,
            result: Some(SessionEntry::UserMessage(Message {
                role: Role::User,
                content: vec![Content::text("hi")],
                model: None,
            })),
            aborted: false,
        });
        assert_eq!(payload["result"], Value::Null);
    }

    #[test]
    fn entry_appended_carries_an_upstream_session_entry() {
        // Not the port's flat `{ "type": "user_message", ... }` enum — a
        // consumer that reads `entry.message.content` has to get upstream's
        // shape, the same one the on-disk file holds.
        let payload = one(&AgentEvent::EntryAppended {
            entry: SessionEntry::UserMessage(Message {
                role: Role::User,
                content: vec![Content::text("hi")],
                model: None,
            }),
        });
        assert_eq!(payload["type"], "entry_appended");
        assert_eq!(payload["entry"]["type"], "message");
        assert_eq!(payload["entry"]["message"]["role"], "user");
        assert_eq!(payload["entry"]["message"]["content"][0]["text"], "hi");
        assert!(payload["entry"]["id"].is_string(), "{payload}");
        assert_eq!(payload["entry"]["parentId"], Value::Null);
    }

    #[test]
    fn session_info_changed_keeps_the_name_field_when_it_is_cleared() {
        assert_eq!(
            one(&AgentEvent::SessionInfoChanged {
                name: Some("my session".into())
            }),
            json!({"type": "session_info_changed", "name": "my session"})
        );
        // Upstream types it `name: string | undefined`, so the field stays
        // present with a null: a consumer distinguishes "renamed to
        // nothing" from "this event carries no name".
        let cleared = one(&AgentEvent::SessionInfoChanged { name: None });
        assert!(cleared.as_object().expect("object").contains_key("name"));
        assert_eq!(cleared["name"], Value::Null);
    }

    #[test]
    fn thinking_level_changed_uses_the_settings_spelling() {
        assert_eq!(
            one(&AgentEvent::ThinkingLevelChanged {
                level: pi_agent_core::hooks::ThinkingLevel::Xhigh
            }),
            json!({"type": "thinking_level_changed", "level": "xhigh"})
        );
    }

    #[test]
    fn agent_end_carries_the_messages_not_a_count() {
        let event = AgentEvent::AgentEnd {
            messages: vec![Message {
                role: Role::User,
                content: vec![Content::text("hi")],
                model: None,
            }],
        };
        let payload = one(&event);
        assert_eq!(payload["type"], "agent_end");
        // Upstream's `agent_end.messages` is the array; the count this port
        // used to emit cannot be assembled into a transcript.
        assert!(payload["messages"].is_array());
        assert_eq!(payload["messages"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn message_start_carries_the_whole_message() {
        let event = AgentEvent::MessageStart {
            message: Message {
                role: Role::Assistant,
                content: Vec::new(),
                model: Some("faux-model".into()),
            },
        };
        let payload = one(&event);
        assert_eq!(payload["type"], "message_start");
        assert_eq!(payload["message"]["role"], "assistant");
        assert_eq!(payload["message"]["model"], "faux-model");
        assert!(payload["message"]["content"].is_array());
    }

    #[test]
    fn message_end_uses_the_upstream_assistant_field_names() {
        let event = AgentEvent::MessageEnd {
            message: assistant_message("done"),
        };
        let payload = one(&event);
        assert_eq!(payload["type"], "message_end");
        assert_eq!(payload["message"]["role"], "assistant");
        assert_eq!(payload["message"]["stopReason"], "stop");
        assert!(payload["message"]["usage"].is_object());
    }

    #[test]
    fn message_update_reports_usage_at_the_top_level() {
        let usage = Usage {
            input: 10,
            output: 4,
            cache_read: 6,
            cache_write: 0,
            total: 20,
            ..Usage::default()
        };
        let event =
            AgentEvent::MessageUpdate(AssistantMessageUpdate::TextDelta { delta: "hi".into() });
        let payloads = agent_event_to_json(&event, 1, usage);
        assert_eq!(payloads.len(), 1);
        let payload = &payloads[0];
        assert_eq!(payload["usage"]["totalTokens"], 20);
        assert_eq!(payload["usage"]["cacheRead"], 6);
        // Delta-only: no cumulative snapshot rides along.
        assert!(payload["assistantMessageEvent"].get("partial").is_none());
        assert_eq!(payload["assistantMessageEvent"]["delta"], "hi");
        assert!(payload["assistantMessageEvent"]["contentIndex"].is_number());
    }

    #[test]
    fn text_and_thinking_deltas_land_on_different_content_indexes() {
        let text = one(&AgentEvent::MessageUpdate(
            AssistantMessageUpdate::TextDelta { delta: "a".into() },
        ));
        let thinking = one(&AgentEvent::MessageUpdate(
            AssistantMessageUpdate::ThinkingDelta { delta: "b".into() },
        ));
        assert_eq!(text["assistantMessageEvent"]["type"], "text_delta");
        assert_eq!(thinking["assistantMessageEvent"]["type"], "thinking_delta");
        assert_ne!(
            text["assistantMessageEvent"]["contentIndex"],
            thinking["assistantMessageEvent"]["contentIndex"],
        );
    }

    #[test]
    fn the_first_tool_call_fragment_is_a_toolcall_start() {
        let event = AgentEvent::MessageUpdate(AssistantMessageUpdate::ToolCallDelta {
            index: 0,
            id: Some("call-1".into()),
            name: Some("bash".into()),
            arguments_delta: Some("{\"a\"".into()),
        });
        let payload = one(&event);
        let inner = &payload["assistantMessageEvent"];
        assert_eq!(inner["type"], "toolcall_start");
        assert_eq!(inner["id"], "call-1");
        assert_eq!(inner["toolName"], "bash");
    }

    #[test]
    fn later_tool_call_fragments_are_plain_deltas() {
        let event = AgentEvent::MessageUpdate(AssistantMessageUpdate::ToolCallDelta {
            index: 0,
            id: None,
            name: None,
            arguments_delta: Some(":1}".into()),
        });
        let payload = one(&event);
        let inner = &payload["assistantMessageEvent"];
        assert_eq!(inner["type"], "toolcall_delta");
        assert_eq!(inner["delta"], ":1}");
        // The id / toolName live on the start event, not on every fragment.
        assert!(inner.get("id").is_none());
    }

    #[test]
    fn tool_events_use_the_upstream_camel_case_keys() {
        let start = one(&AgentEvent::ToolExecutionStart {
            parent_tool_call_id: None,
            call: ToolCall {
                id: "call-1".into(),
                name: "bash".into(),
                arguments: json!({"command": "ls"}),
            },
        });
        assert_eq!(start["toolCallId"], "call-1");
        assert_eq!(start["toolName"], "bash");
        assert_eq!(start["args"]["command"], "ls");

        let update = one(&AgentEvent::ToolExecutionUpdate {
            parent_tool_call_id: None,
            tool_call_id: "call-1".into(),
            tool_name: "bash".into(),
            delta: "partial".into(),
        });
        assert_eq!(update["toolCallId"], "call-1");
        assert_eq!(update["toolName"], "bash");
        // Upstream's `partialResult` is an `AgentToolResult`.
        assert_eq!(
            update["partialResult"],
            json!({"content": [{"type": "text", "text": "partial"}]})
        );
    }

    #[test]
    fn nested_tool_events_carry_parent_tool_call_id() {
        let start = one(&AgentEvent::ToolExecutionStart {
            parent_tool_call_id: Some("call-1".into()),
            call: ToolCall {
                id: "call-1/1".into(),
                name: "read".into(),
                arguments: json!({}),
            },
        });
        assert_eq!(start["parentToolCallId"], "call-1");
        let top_level = one(&AgentEvent::ToolExecutionStart {
            parent_tool_call_id: None,
            call: ToolCall {
                id: "call-1".into(),
                name: "codemode".into(),
                arguments: json!({}),
            },
        });
        assert!(top_level.get("parentToolCallId").is_none());
    }

    #[test]
    fn tool_execution_end_carries_the_result_and_the_error_flag() {
        let event = AgentEvent::ToolExecutionEnd {
            parent_tool_call_id: None,
            result: ToolResult {
                tool_call_id: "call-1".into(),
                content: Box::new(Content::text("boom")),
                is_error: true,
                details: None,
                added_tool_names: None,
                images: Vec::new(),
            },
            tool_name: "bash".into(),
            duration_ms: 12,
        };
        let payload = one(&event);
        assert_eq!(payload["toolCallId"], "call-1");
        assert_eq!(payload["toolName"], "bash");
        assert_eq!(payload["isError"], true);
        assert!(payload["result"].is_object() || payload["result"].is_array());
    }

    #[test]
    fn tool_execution_end_result_is_content_and_details() {
        let event = AgentEvent::ToolExecutionEnd {
            parent_tool_call_id: None,
            result: ToolResult {
                tool_call_id: "call-1".into(),
                content: Box::new(Content::text("ok")),
                is_error: false,
                details: Some(json!({"lines": 3})),
                added_tool_names: None,
                images: Vec::new(),
            },
            tool_name: "bash".into(),
            duration_ms: 12,
        };
        // Upstream's `result` is `{ content, details }`; there is no
        // separate details event.
        let payload = one(&event);
        assert_eq!(payload["type"], "tool_execution_end");
        assert_eq!(
            payload["result"],
            json!({"content": [{"type": "text", "text": "ok"}], "details": {"lines": 3}})
        );
    }

    #[test]
    fn a_user_message_is_bracketed_by_start_and_end() {
        let event = AgentEvent::UserMessage(Message {
            role: Role::User,
            content: vec![Content::text("hello")],
            model: None,
        });
        let payloads = agent_event_to_json(&event, 1, Usage::default());
        assert_eq!(payloads.len(), 2);
        assert_eq!(payloads[0]["type"], "message_start");
        assert_eq!(payloads[1]["type"], "message_end");
        assert_eq!(payloads[0]["message"]["role"], "user");
        assert_eq!(payloads[1]["message"], payloads[0]["message"]);
    }

    #[test]
    fn a_tool_result_message_is_bracketed_too() {
        let event = AgentEvent::ToolResultMessage(Message {
            role: Role::Tool,
            content: vec![Content::ToolResult(ToolResult {
                tool_call_id: "call-1".into(),
                content: Box::new(Content::text("done")),
                is_error: false,
                details: None,
                added_tool_names: None,
                images: Vec::new(),
            })],
            model: None,
        });
        let payloads = agent_event_to_json(&event, 1, Usage::default());
        assert_eq!(payloads.len(), 2);
        assert_eq!(payloads[0]["type"], "message_start");
        assert_eq!(payloads[1]["type"], "message_end");
        // Upstream's role is `toolResult`, and the message names the tool.
        let message = &payloads[0]["message"];
        assert_eq!(message["role"], "toolResult");
        assert_eq!(message["toolCallId"], "call-1");
        assert_eq!(message["isError"], false);
        assert_eq!(
            message["content"],
            json!([{"type": "text", "text": "done"}])
        );
    }

    #[test]
    fn assistant_messages_use_the_ai_sdk_spellings() {
        let message = Message {
            role: Role::Assistant,
            content: vec![Content::ToolCall(ToolCall {
                id: "call-9".into(),
                name: "read".into(),
                arguments: json!({"path": "a"}),
            })],
            model: Some("claude-sonnet-4-5".into()),
        };
        let wire = message_to_wire(&message);
        assert_eq!(wire["role"], "assistant");
        assert_eq!(wire["stopReason"], "toolUse");
        assert_eq!(wire["api"], "anthropic-messages");
        assert_eq!(wire["content"][0]["type"], "toolCall");
        assert_eq!(wire["content"][0]["arguments"], json!({"path": "a"}));
    }

    #[test]
    fn turn_end_carries_the_message_and_the_tool_results() {
        let event = AgentEvent::TurnEnd {
            message: assistant_message("done"),
            tool_results: Vec::new(),
        };
        let payloads = agent_event_to_json(&event, 3, Usage::default());
        assert_eq!(payloads.len(), 1);
        let payload = &payloads[0];
        assert_eq!(payload["type"], "turn_end");
        assert_eq!(payload["turn"], 3);
        // Upstream's `toolResults` is the array of result messages.
        assert!(payload["toolResults"].is_array());
    }

    #[test]
    fn the_session_header_opens_the_stream() {
        let header = session_header(
            "abc",
            "2026-10-13T00:00:00.000Z",
            std::path::Path::new("/tmp"),
        );
        assert_eq!(header["type"], "session");
        assert_eq!(header["version"], CURRENT_SESSION_VERSION);
        assert_eq!(header["id"], "abc");
        assert_eq!(header["cwd"], "/tmp");
    }
}
