//! Upstream's RPC envelope dialect.
//!
//! `pi --rpc` speaks strict JSON-RPC 2.0 (`{"jsonrpc":"2.0",...}` in,
//! `{"jsonrpc":"2.0",...}` out). Upstream pi 1.1.0 speaks a *different*
//! protocol on the same stdio transport: a custom envelope with a `type`
//! discriminator instead of a `method`, and
//! `{ id?, type: "response", command, success, data? }` out
//! (`packages/coding-agent/src/modes/rpc/rpc-types.ts`). A script written
//! for either side failed against the other, because the two are not
//! interchangeable at the byte level.
//!
//! This module implements the upstream envelope on top of the same agent,
//! event pump and turn machinery the JSON-RPC path uses. The dialect is
//! chosen from the *first* line of stdin (see [`is_json_rpc_line`]), so a
//! caller never has to declare which one it speaks.
//!
//! Two shapes differ from the JSON-RPC path and both are upstream's:
//!
//! * events are emitted **bare** — the `agent_event_to_json` object
//!   itself, with no `notification` wrapper;
//! * a failure answers `{"success": false, "error": "..."}`, never a
//!   numeric JSON-RPC error code.
//!
//! Commands this port does not implement answer `success: false` with an
//! explicit reason. They are never faked into a success, because a
//! client that sees `"success": true` with no work done behind it has no
//! way to recover.

use serde_json::{json, Value};

/// The wire dialect a `pi --rpc` session speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// Strict JSON-RPC 2.0 (`"jsonrpc": "2.0"` framing).
    JsonRpc,
    /// Upstream's custom command/response envelope.
    Upstream,
}

impl Dialect {
    /// Name used in diagnostics and tests.
    pub fn name(self) -> &'static str {
        match self {
            Dialect::JsonRpc => "json-rpc",
            Dialect::Upstream => "upstream-envelope",
        }
    }

    /// Shape a command reply.
    ///
    /// `result` carries the `data` payload for a success; `Err` is the
    /// human-readable failure message.
    pub fn reply(
        self,
        id: Option<&Value>,
        command: &str,
        result: Result<Option<Value>, String>,
    ) -> Value {
        match (self, result) {
            (Dialect::JsonRpc, Ok(data)) => json!({
                "jsonrpc": super::protocol::JSONRPC_VERSION,
                "id": id.cloned().unwrap_or(Value::Null),
                "result": data.unwrap_or(Value::Null),
            }),
            (Dialect::JsonRpc, Err(message)) => {
                // JSON-RPC has no message-only error: map the envelope's
                // failure text onto the generic internal-error code so the
                // client still learns what happened.
                let code = if message.starts_with("Unknown command") {
                    super::error::codes::METHOD_NOT_FOUND
                } else {
                    super::error::codes::INTERNAL_ERROR
                };
                json!({
                    "jsonrpc": super::protocol::JSONRPC_VERSION,
                    "id": id.cloned().unwrap_or(Value::Null),
                    "error": { "code": code, "message": message },
                })
            }
            (Dialect::Upstream, Ok(data)) => {
                let mut value = json!({
                    "type": "response",
                    "command": command,
                    "success": true,
                });
                if let Some(id) = id {
                    value["id"] = id.clone();
                }
                if let Some(data) = data {
                    value["data"] = data;
                }
                value
            }
            (Dialect::Upstream, Err(message)) => {
                let mut value = json!({
                    "type": "response",
                    "command": command,
                    "success": false,
                    "error": message,
                });
                if let Some(id) = id {
                    value["id"] = id.clone();
                }
                value
            }
        }
    }

    /// Shape an agent event.
    ///
    /// JSON-RPC wraps the payload in a `notification`; upstream emits the
    /// event object on its own. The *payload* is identical either way, so
    /// a client only has to learn where to look.
    pub fn event(self, payload: Value) -> Value {
        match self {
            Dialect::JsonRpc => json!({
                "jsonrpc": super::protocol::JSONRPC_VERSION,
                "method": "event",
                "params": payload,
            }),
            Dialect::Upstream => payload,
        }
    }
}

/// Choose the dialect for `line`, the session's first line.
///
/// `"jsonrpc": "2.0"` selects JSON-RPC; an object carrying a string
/// `type` selects the upstream envelope. Anything else — an array, a bare
/// number, unparseable text — stays on JSON-RPC, because a line that is
/// not a command in either dialect is a *parse* error, and the JSON-RPC
/// `-32700` reply is the one the existing clients already handle.
pub fn detect(line: &str) -> Dialect {
    let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
        return Dialect::JsonRpc;
    };
    if value
        .get("jsonrpc")
        .and_then(Value::as_str)
        .is_some_and(|version| version == super::protocol::JSONRPC_VERSION)
    {
        return Dialect::JsonRpc;
    }
    if value.get("type").and_then(Value::as_str).is_some() {
        return Dialect::Upstream;
    }
    Dialect::JsonRpc
}

/// Whether `line` is a strict JSON-RPC 2.0 frame.
///
/// A line counts as JSON-RPC when it is a JSON object whose `jsonrpc`
/// field is exactly `"2.0"`. Everything else — an upstream command, an
/// array, a bare number, unparseable text — selects the envelope
/// dialect, so a malformed first line still gets the "unknown command"
/// treatment instead of a protocol-level parse error.
pub fn is_json_rpc_line(line: &str) -> bool {
    serde_json::from_str::<Value>(line.trim())
        .ok()
        .and_then(|value| {
            value
                .get("jsonrpc")
                .and_then(Value::as_str)
                .map(|version| version == super::protocol::JSONRPC_VERSION)
        })
        .unwrap_or(false)
}

/// One parsed upstream command.
#[derive(Debug, Clone)]
pub struct Command {
    /// Caller-supplied correlation id, echoed on the response.
    pub id: Option<String>,
    /// The `type` discriminator, e.g. `prompt`.
    pub kind: String,
    /// The rest of the object, including `type`.
    pub params: Value,
}

impl Command {
    /// Parse an upstream command object.
    ///
    /// The error text matches upstream's, so a client that matches on it
    /// behaves the same against both builds.
    pub fn parse(value: &Value) -> Result<Self, String> {
        let Some(object) = value.as_object() else {
            return Err("Invalid command: expected a JSON object".to_string());
        };
        let Some(kind) = object.get("type").and_then(Value::as_str) else {
            return Err("Invalid command: missing \"type\"".to_string());
        };
        let id = match object.get("id") {
            Some(Value::String(id)) => Some(id.clone()),
            Some(Value::Null) | None => None,
            Some(other) => Some(other.to_string()),
        };
        Ok(Command {
            id,
            kind: kind.to_string(),
            params: value.clone(),
        })
    }

    /// The `id` as a JSON value for response framing.
    pub fn id_value(&self) -> Option<Value> {
        self.id.as_ref().map(|id| Value::String(id.clone()))
    }

    /// A required string field.
    pub fn string_field(&self, name: &str) -> Result<&str, String> {
        self.params
            .get(name)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{} requires \"{name}\"", self.kind))
    }

    /// An optional string field.
    pub fn optional_string(&self, name: &str) -> Option<&str> {
        self.params.get(name).and_then(Value::as_str)
    }

    /// A required boolean field.
    pub fn bool_field(&self, name: &str) -> Result<bool, String> {
        self.params
            .get(name)
            .and_then(Value::as_bool)
            .ok_or_else(|| format!("{} requires \"{name}\"", self.kind))
    }
}

/// The upstream command names this port answers, plus what each one does.
///
/// Kept as data rather than a `match` arm so `/help`-style listings and
/// the "not implemented" set cannot drift apart: the dispatcher looks a
/// name up here and reports [`CommandInfo::implemented`] when it is
/// `false`, which is exactly the behaviour a caller sees.
pub const COMMANDS: &[CommandInfo] = &[
    CommandInfo {
        name: "prompt",
        implemented: true,
    },
    CommandInfo {
        name: "steer",
        implemented: true,
    },
    CommandInfo {
        name: "follow_up",
        implemented: true,
    },
    CommandInfo {
        name: "abort",
        implemented: true,
    },
    CommandInfo {
        name: "clear_queue",
        implemented: true,
    },
    CommandInfo {
        name: "new_session",
        implemented: true,
    },
    CommandInfo {
        name: "get_state",
        implemented: true,
    },
    CommandInfo {
        name: "set_model",
        implemented: true,
    },
    CommandInfo {
        name: "cycle_model",
        implemented: true,
    },
    CommandInfo {
        name: "get_available_models",
        implemented: true,
    },
    CommandInfo {
        name: "set_thinking_level",
        implemented: true,
    },
    CommandInfo {
        name: "cycle_thinking_level",
        implemented: true,
    },
    CommandInfo {
        name: "get_available_thinking_levels",
        implemented: true,
    },
    CommandInfo {
        name: "set_steering_mode",
        implemented: true,
    },
    CommandInfo {
        name: "set_follow_up_mode",
        implemented: true,
    },
    CommandInfo {
        name: "compact",
        implemented: true,
    },
    CommandInfo {
        name: "set_auto_compaction",
        implemented: true,
    },
    CommandInfo {
        name: "set_auto_retry",
        implemented: true,
    },
    CommandInfo {
        name: "abort_retry",
        implemented: true,
    },
    CommandInfo {
        name: "bash",
        implemented: true,
    },
    CommandInfo {
        name: "abort_bash",
        implemented: true,
    },
    CommandInfo {
        name: "get_session_stats",
        implemented: true,
    },
    CommandInfo {
        name: "export_html",
        implemented: true,
    },
    CommandInfo {
        name: "switch_session",
        implemented: true,
    },
    CommandInfo {
        name: "fork",
        implemented: true,
    },
    CommandInfo {
        name: "clone",
        implemented: true,
    },
    CommandInfo {
        name: "get_fork_messages",
        implemented: true,
    },
    CommandInfo {
        name: "get_entries",
        implemented: true,
    },
    CommandInfo {
        name: "get_tree",
        implemented: true,
    },
    CommandInfo {
        name: "get_last_assistant_text",
        implemented: true,
    },
    CommandInfo {
        name: "set_session_name",
        implemented: true,
    },
    CommandInfo {
        name: "get_messages",
        implemented: true,
    },
    CommandInfo {
        name: "get_commands",
        implemented: true,
    },
];

/// One row of [`COMMANDS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandInfo {
    /// The `type` value the command is sent under.
    pub name: &'static str,
    /// Whether this port can serve the command.
    pub implemented: bool,
}

/// The failure message for a command this port does not implement.
pub fn not_implemented(name: &str) -> String {
    format!("{name} is not implemented in the Rust port")
}

/// Every upstream command name, for `get_commands` and diagnostics.
pub fn command_names() -> Vec<&'static str> {
    COMMANDS.iter().map(|command| command.name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_rpc_lines_are_recognised() {
        assert!(is_json_rpc_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"prompt"}"#
        ));
        assert!(is_json_rpc_line("  { \"jsonrpc\" : \"2.0\" }  "));
    }

    #[test]
    fn detect_falls_back_to_json_rpc_for_non_commands() {
        assert_eq!(detect("not json at all"), Dialect::JsonRpc);
        assert_eq!(detect("[1,2,3]"), Dialect::JsonRpc);
        assert_eq!(detect(r#"{"jsonrpc":"1.0"}"#), Dialect::JsonRpc);
        assert_eq!(detect(r#"{"no":"discriminator"}"#), Dialect::JsonRpc);
    }

    #[test]
    fn detect_routes_each_real_protocol_to_its_dialect() {
        assert_eq!(
            detect(r#"{"jsonrpc":"2.0","id":1,"method":"prompt"}"#),
            Dialect::JsonRpc
        );
        assert_eq!(
            detect(r#"{"type":"prompt","message":"hi"}"#),
            Dialect::Upstream
        );
    }

    #[test]
    fn upstream_commands_select_the_envelope() {
        assert!(!is_json_rpc_line(r#"{"type":"prompt","message":"hi"}"#));
        assert!(!is_json_rpc_line("not json at all"));
        assert!(!is_json_rpc_line("[1,2,3]"));
        assert!(
            !is_json_rpc_line(r#"{"jsonrpc":"1.0"}"#),
            "a wrong version is not JSON-RPC 2.0"
        );
    }

    #[test]
    fn a_command_parses_its_type_and_id() {
        let command =
            Command::parse(&json!({"id": "7", "type": "prompt", "message": "hi"})).expect("parse");
        assert_eq!(command.kind, "prompt");
        assert_eq!(command.id.as_deref(), Some("7"));
        assert_eq!(command.string_field("message").unwrap(), "hi");
    }

    #[test]
    fn a_command_without_a_type_is_rejected() {
        assert_eq!(
            Command::parse(&json!({"message": "hi"})).unwrap_err(),
            "Invalid command: missing \"type\""
        );
        assert!(Command::parse(&json!([1])).is_err());
    }

    #[test]
    fn the_upstream_reply_shape_matches_the_typescript_union() {
        let ok = Dialect::Upstream.reply(None, "prompt", Ok(None));
        assert_eq!(
            ok,
            json!({"type": "response", "command": "prompt", "success": true})
        );

        let with_data = Dialect::Upstream.reply(
            Some(&json!("7")),
            "get_state",
            Ok(Some(json!({"sessionId": "s"}))),
        );
        assert_eq!(
            with_data,
            json!({"id": "7", "type": "response", "command": "get_state", "success": true,
                   "data": {"sessionId": "s"}})
        );

        let failed = Dialect::Upstream.reply(None, "nope", Err("Unknown command: nope".into()));
        assert_eq!(
            failed,
            json!({"type": "response", "command": "nope", "success": false,
                   "error": "Unknown command: nope"})
        );
    }

    #[test]
    fn the_json_rpc_reply_shape_is_unchanged() {
        let ok = Dialect::JsonRpc.reply(Some(&json!(1)), "prompt", Ok(Some(json!({"turn": 1}))));
        assert_eq!(
            ok,
            json!({"jsonrpc": "2.0", "id": 1, "result": {"turn": 1}})
        );
        let failed = Dialect::JsonRpc.reply(Some(&json!(1)), "nope", Err("Unknown method".into()));
        assert_eq!(
            failed,
            json!({"jsonrpc": "2.0", "id": 1,
                   "error": {"code": super::super::error::codes::INTERNAL_ERROR,
                             "message": "Unknown method"}})
        );
    }

    #[test]
    fn events_are_bare_in_the_envelope_and_wrapped_in_json_rpc() {
        let payload = json!({"type": "agent_settled"});
        assert_eq!(Dialect::Upstream.event(payload.clone()), payload);
        assert_eq!(
            Dialect::JsonRpc.event(payload),
            json!({"jsonrpc": "2.0", "method": "event", "params": {"type": "agent_settled"}})
        );
    }

    /// Every `type` in upstream's `RpcCommand` union
    /// (`rpc-types.ts:22-78`), in source order. A name missing from this
    /// list silently becomes "Unknown command" for a client written
    /// against upstream, which is the failure this test exists to catch.
    const UPSTREAM_COMMAND_NAMES: [&str; 33] = [
        "prompt",
        "steer",
        "follow_up",
        "abort",
        "clear_queue",
        "new_session",
        "get_state",
        "set_model",
        "cycle_model",
        "get_available_models",
        "set_thinking_level",
        "cycle_thinking_level",
        "get_available_thinking_levels",
        "set_steering_mode",
        "set_follow_up_mode",
        "compact",
        "set_auto_compaction",
        "set_auto_retry",
        "abort_retry",
        "bash",
        "abort_bash",
        "get_session_stats",
        "export_html",
        "switch_session",
        "fork",
        "clone",
        "get_fork_messages",
        "get_entries",
        "get_tree",
        "get_last_assistant_text",
        "set_session_name",
        "get_messages",
        "get_commands",
    ];

    #[test]
    fn every_upstream_command_is_classified() {
        assert_eq!(
            command_names(),
            UPSTREAM_COMMAND_NAMES.to_vec(),
            "the classified command list drifted from upstream's union"
        );
        assert!(
            COMMANDS.iter().any(|command| command.implemented),
            "at least the prompt/state surface must be served"
        );
    }
}
