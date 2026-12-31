//! The `--mode json` wire contract, exercised through the public API.
//!
//! The per-event mapping lives in
//! [`pi_coding_agent::rpc::events::agent_event_to_json`] so the print feed
//! and the RPC feed cannot drift, and its unit tests live next to it. This
//! file pins the same shape from *outside* the crate: it is the surface a
//! downstream script binds to, so a change that keeps the unit tests green
//! but moves a key name still fails here.
//!
//! The reference is `packages/coding-agent/src/modes/json-event.ts` and the
//! table in `packages/coding-agent/docs/json.md`. The short version of the
//! rules: camelCase tool keys, full `message` on `message_start` /
//! `message_end`, a top-level `usage` on `message_update`, delta-only
//! streaming payloads, and a `message_start` / `message_end` bracket around
//! *every* role.

#![cfg(not(target_arch = "wasm32"))]

use pi_agent_core::{AgentEvent, AssistantMessageUpdate};
use pi_coding_agent::rpc::events::{agent_event_to_json, session_header};
use pi_protocol::{
    AssistantMessage, Content, Message, Role, StopReason, ToolCall, ToolResult, Usage,
};
use serde_json::{json, Value};

fn assistant_message(text: &str) -> AssistantMessage {
    AssistantMessage {
        model: "faux-model".into(),
        content: vec![Content::text(text)],
        stop_reason: StopReason::Stop,
        usage: Usage::default(),
        error_message: None,
    }
}

fn translate(event: &AgentEvent) -> Vec<Value> {
    agent_event_to_json(event, 1, Usage::default())
}

fn one(event: &AgentEvent) -> Value {
    let payloads = translate(event);
    assert_eq!(payloads.len(), 1, "{payloads:?}");
    payloads.into_iter().next().expect("one payload")
}

#[test]
fn the_session_header_is_the_first_object_a_reader_meets() {
    let header = session_header(
        "sess-1",
        "2026-10-13T00:00:00.000Z",
        std::path::Path::new("/w"),
    );
    assert_eq!(
        header,
        json!({
            "type": "session",
            "version": 3,
            "id": "sess-1",
            "timestamp": "2026-10-13T00:00:00.000Z",
            "cwd": "/w",
        })
    );
}

#[test]
fn run_brackets_are_bare_objects() {
    assert_eq!(one(&AgentEvent::AgentStart), json!({"type": "agent_start"}));
    assert_eq!(one(&AgentEvent::TurnStart), json!({"type": "turn_start"}));
    assert_eq!(
        one(&AgentEvent::AgentSettled),
        json!({"type": "agent_settled"})
    );
}

#[test]
fn agent_end_carries_the_message_log() {
    let event = AgentEvent::AgentEnd {
        messages: vec![Message {
            role: Role::Assistant,
            content: vec![Content::text("hi")],
            model: Some("faux-model".into()),
        }],
    };
    let payload = one(&event);
    assert_eq!(payload["messages"].as_array().map(Vec::len), Some(1));
}

#[test]
fn message_start_carries_the_message_not_just_the_model() {
    let event = AgentEvent::MessageStart {
        message: Message {
            role: Role::Assistant,
            content: Vec::new(),
            model: Some("claude-3-5-sonnet".into()),
        },
    };
    let payload = one(&event);
    assert_eq!(payload["message"]["model"], "claude-3-5-sonnet");
    assert_eq!(payload["message"]["role"], "assistant");
    assert!(payload["message"]["content"].is_array());
}

#[test]
fn message_end_carries_the_full_assistant_message() {
    let event = AgentEvent::MessageEnd {
        message: assistant_message("done"),
    };
    let payload = one(&event);
    assert_eq!(payload["message"]["role"], "assistant");
    assert_eq!(payload["message"]["stopReason"], "stop");
    assert!(payload["message"]["usage"].is_object());
}

#[test]
fn streaming_updates_report_usage_and_carry_no_snapshot() {
    let usage = Usage {
        input: 5,
        output: 2,
        cache_read: 0,
        cache_write: 0,
        total: 7,
        ..Usage::default()
    };
    let event = AgentEvent::MessageUpdate(AssistantMessageUpdate::TextDelta {
        delta: "hello".into(),
    });
    let payloads = agent_event_to_json(&event, 1, usage);
    let inner = &payloads[0]["assistantMessageEvent"];
    assert_eq!(inner["type"], "text_delta");
    assert_eq!(inner["delta"], "hello");
    assert!(inner["contentIndex"].is_number());
    assert!(inner.get("partial").is_none());
    assert_eq!(payloads[0]["usage"]["totalTokens"], 7);
}

#[test]
fn thinking_deltas_stay_distinguishable_from_text() {
    let event = AgentEvent::MessageUpdate(AssistantMessageUpdate::ThinkingDelta {
        delta: "reasoning".into(),
    });
    assert_eq!(
        one(&event)["assistantMessageEvent"]["type"],
        "thinking_delta"
    );
}

#[test]
fn a_tool_call_starts_once_and_then_streams_deltas() {
    let start = one(&AgentEvent::MessageUpdate(
        AssistantMessageUpdate::ToolCallDelta {
            index: 0,
            id: Some("call-1".into()),
            name: Some("read".into()),
            arguments_delta: Some("{\"path\":".into()),
        },
    ));
    let inner = start["assistantMessageEvent"].clone();
    assert_eq!(inner["type"], "toolcall_start");
    assert_eq!(inner["id"], "call-1");
    assert_eq!(inner["toolName"], "read");

    let rest = one(&AgentEvent::MessageUpdate(
        AssistantMessageUpdate::ToolCallDelta {
            index: 0,
            id: None,
            name: None,
            arguments_delta: Some("\"x\"}".into()),
        },
    ));
    assert_eq!(rest["assistantMessageEvent"]["type"], "toolcall_delta");
}

#[test]
fn tool_events_use_camel_case_keys() {
    let start = one(&AgentEvent::ToolExecutionStart {
        parent_tool_call_id: None,
        call: ToolCall {
            id: "call-1".into(),
            name: "read".into(),
            arguments: json!({"path": "/tmp/x"}),
        },
    });
    assert_eq!(start["toolCallId"], "call-1");
    assert_eq!(start["toolName"], "read");
    assert_eq!(start["args"]["path"], "/tmp/x");

    let update = one(&AgentEvent::ToolExecutionUpdate {
        parent_tool_call_id: None,
        tool_call_id: "call-1".into(),
        tool_name: "read".into(),
        delta: "partial line".into(),
    });
    assert_eq!(update["toolCallId"], "call-1");
    assert_eq!(update["toolName"], "read");
    // Upstream's `partialResult` is an `AgentToolResult`.
    assert_eq!(
        update["partialResult"],
        json!({"content": [{"type": "text", "text": "partial line"}]})
    );

    let end = one(&AgentEvent::ToolExecutionEnd {
        parent_tool_call_id: None,
        result: ToolResult {
            tool_call_id: "call-1".into(),
            content: Box::new(Content::text("ok")),
            is_error: false,
            details: None,
            added_tool_names: None,
            images: Vec::new(),
        },
        tool_name: "read".into(),
        duration_ms: 7,
    });
    assert_eq!(end["toolCallId"], "call-1");
    assert_eq!(end["toolName"], "read");
    assert_eq!(end["isError"], false);
}

#[test]
fn structured_tool_details_ride_in_the_result() {
    let payloads = translate(&AgentEvent::ToolExecutionEnd {
        parent_tool_call_id: None,
        result: ToolResult {
            tool_call_id: "call-1".into(),
            content: Box::new(Content::text("ok")),
            is_error: false,
            details: Some(json!({"lines": 3})),
            added_tool_names: None,
            images: Vec::new(),
        },
        tool_name: "read".into(),
        duration_ms: 12,
    });
    // Upstream's `result` is `{ content, details }`; no second object.
    assert_eq!(payloads.len(), 1);
    assert_eq!(
        payloads[0]["result"],
        json!({"content": [{"type": "text", "text": "ok"}], "details": {"lines": 3}})
    );
}

#[test]
fn turn_end_carries_the_message_and_the_results() {
    let event = AgentEvent::TurnEnd {
        message: assistant_message("done"),
        tool_results: Vec::new(),
    };
    let payload = one(&event);
    assert_eq!(payload["message"]["role"], "assistant");
    assert!(payload["toolResults"].is_array());
}

#[test]
fn every_role_is_bracketed_by_message_start_and_end() {
    for message in [
        Message {
            role: Role::User,
            content: vec![Content::text("hi")],
            model: None,
        },
        Message {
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
        },
    ] {
        let payloads = translate(&AgentEvent::UserMessage(message.clone()));
        assert_eq!(payloads.len(), 2, "{payloads:?}");
        assert_eq!(payloads[0]["type"], "message_start");
        assert_eq!(payloads[1]["type"], "message_end");
        assert_eq!(payloads[0]["message"], payloads[1]["message"]);
    }
}

#[test]
fn an_error_is_a_single_object() {
    let event = AgentEvent::Error("boom".into());
    assert_eq!(one(&event), json!({"type": "error", "message": "boom"}));
}
