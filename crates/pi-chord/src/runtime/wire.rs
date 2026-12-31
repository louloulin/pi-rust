//! JSON frames between two hosts (or a host and a client) — port of
//! `packages/chord/src/wire.ts`.
//!
//! Ids are chosen by the side that creates the hold, call or subscription;
//! every frame type has one direction, so ids never collide:
//!
//! * consumer to provider: `hold`, `release`, `call`, `cancel`, `sub`, `unsub`,
//!   `resync`
//! * provider to consumer: `shape`, `gone`, `result`, `state`
//! * both: `hello`, `ping`, `pong`, `bye`, `root_end`, `ack`
//! * parent to child: `invalidate`, `prepare`, `commit`, `abort`, `retire`
//! * child to parent: `vote`
//!
//! Payloads (hold inputs, call args, results, snapshots) stay
//! [`serde_json::Value`]: they are validated where they are used, against the
//! contract. [`parse_frame`] applies the same checks as upstream's `isFrame`:
//! types, integer minimums, non-empty names, and the literal-only flags.
//!
//! JSON `null` and an absent field differ for the optional payload fields
//! (`value`, `args`, `input`): upstream reads absent as `undefined`.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::contract::Description;
use super::errors::{ChordError, ChordErrorCode};

/// The link protocol version, announced in `hello`. Peers of different
/// versions do not talk: the side that notices closes the link with reason
/// `protocol-version <its version>`.
pub const PROTOCOL_VERSION: u64 = 4;

/// Keeps `null` distinct from an absent field.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// A call tree's identity on the wire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RootRef {
    /// Root id.
    pub root_id: String,
    /// Code version the root started on.
    pub code_version: u64,
}

/// An error on the wire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireError {
    /// Error code.
    pub code: ChordErrorCode,
    /// Message including the `code/reason: ` prefix.
    pub message: String,
    /// Finer cause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Options of a reload as they cross links.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireReloadOptions {
    /// Plugins to remove.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove: Option<Vec<String>>,
    /// Gate deadline in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_deadline: Option<f64>,
    /// Retire deadline in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retire_deadline: Option<f64>,
}

/// A child's prepared reload, sent with its vote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireReloadReport {
    /// The new code version.
    pub code_version: i64,
    /// The previous code version.
    pub previous: i64,
    /// Plugins whose code changed.
    pub changed: Vec<String>,
    /// Plugins removed.
    pub removed: Vec<String>,
    /// Plugins prepared.
    pub prepared: Vec<String>,
    /// Plugins gated.
    pub gated: Vec<String>,
}

/// Whether a peer is a full host or a client.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PeerKind {
    /// A host: addressable, has roots and code versions.
    Host,
    /// A client: no roots, no reload votes, not addressable.
    Client,
}

/// How a `state` frame carries its payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StateAs {
    /// A full value.
    Snap,
    /// A full value that replaces a diverged one.
    Reset,
    /// Delta operations.
    Ops,
    /// The member failed.
    Error,
}

/// One link frame. The `t` field is the discriminant.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Frame {
    /// First frame of both sides.
    Hello {
        /// The link protocol version (absent: 1).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protocol: Option<u64>,
        /// Sender's host name.
        name: String,
        /// Host or client.
        kind: PeerKind,
        /// Sender's code version.
        #[serde(rename = "codeVersion")]
        code_version: u64,
        /// The sender acknowledges what it receives.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        acks: Option<bool>,
    },
    /// Every frame received so far except `ack` frames, once processed.
    Ack {
        /// Count, at least 1.
        n: u64,
    },
    /// Consumer asks for an object.
    Hold {
        /// Hold id.
        id: u64,
        /// Target host name.
        at: String,
        /// The consumer's contract token.
        token: Description,
        /// Normalized with the consumer's contract.
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        input: Option<Value>,
        /// A forwarded principal; honoured only from the parent link.
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        principal: Option<Value>,
        /// The client connection the hold comes from.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<String>,
        /// `false`: no state for this hold until `sub`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<bool>,
        /// `true`: the consumer already has values.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        again: Option<bool>,
    },
    /// Consumer drops a hold.
    Release {
        /// Hold id.
        id: u64,
    },
    /// Provider announces the shape of a hold.
    Shape {
        /// Hold id.
        id: u64,
        /// Variant name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        variant: Option<String>,
        /// Member names.
        members: Vec<String>,
        /// Provider contract fingerprint.
        contract: String,
        /// State members whose snapshots follow this frame.
        state: Vec<String>,
    },
    /// Provider ends a hold.
    Gone {
        /// Hold id.
        id: u64,
        /// Why.
        error: WireError,
    },
    /// Consumer calls a method.
    Call {
        /// Call id.
        id: u64,
        /// Hold id.
        hold: u64,
        /// Method name.
        member: String,
        /// Arguments.
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        args: Option<Value>,
        /// Absent: the receiving host starts a root.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<RootRef>,
    },
    /// Provider answers a call.
    Result {
        /// Call id.
        id: u64,
        /// The value.
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        value: Option<Value>,
        /// The failure.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<WireError>,
    },
    /// Consumer cancels a call.
    Cancel {
        /// Call id.
        id: u64,
    },
    /// Starts the state of a hold opened with `state: false`.
    Sub {
        /// Hold id.
        hold: u64,
    },
    /// Stops the state of a hold.
    Unsub {
        /// Hold id.
        hold: u64,
    },
    /// Sends member `m` again as a reset.
    Resync {
        /// Hold id.
        hold: u64,
        /// Member name.
        m: String,
    },
    /// A state member's snapshot, reset, ops or error.
    State {
        /// Hold id.
        hold: u64,
        /// Member name.
        m: String,
        /// How the payload is carried.
        #[serde(rename = "as")]
        kind: StateAs,
        /// `snap`/`reset` without `value`: the value is undefined.
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        value: Option<Value>,
        /// Encoded with the stream's delta encoder.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ops: Option<Vec<Vec<Value>>>,
        /// The failure.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<WireError>,
    },
    /// Liveness probe.
    Ping {
        /// Counter.
        n: i64,
    },
    /// Liveness answer.
    Pong {
        /// Counter.
        n: i64,
    },
    /// Ends the link.
    Bye {
        /// `protocol-version <n>`: the sender speaks version n.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The root ended at its origin: its leases on objects end.
    RootEnd {
        /// Root id.
        #[serde(rename = "rootId")]
        root_id: String,
    },
    /// Invalidate cached objects matching a pattern.
    Invalidate {
        /// Pattern.
        pattern: serde_json::Map<String, Value>,
    },
    /// Phase 1 of a reload.
    Prepare {
        /// Reload id.
        reload: u64,
        /// The new code version.
        #[serde(rename = "codeVersion")]
        code_version: u64,
        /// Plugins to load.
        plugins: Vec<String>,
        /// Reload options.
        options: WireReloadOptions,
    },
    /// A child's vote on a prepared reload.
    Vote {
        /// Reload id.
        reload: u64,
        /// Refusal.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<WireError>,
        /// What the child prepared.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        report: Option<WireReloadReport>,
    },
    /// Phase 2 of a reload.
    Commit {
        /// Reload id.
        reload: u64,
    },
    /// The parent dropped `codeVersion`.
    Retire {
        /// Dropped version.
        #[serde(rename = "codeVersion")]
        code_version: u64,
    },
    /// A reload was abandoned.
    Abort {
        /// Reload id.
        reload: u64,
    },
}

impl Frame {
    /// The `t` discriminant.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Hello { .. } => "hello",
            Self::Ack { .. } => "ack",
            Self::Hold { .. } => "hold",
            Self::Release { .. } => "release",
            Self::Shape { .. } => "shape",
            Self::Gone { .. } => "gone",
            Self::Call { .. } => "call",
            Self::Result { .. } => "result",
            Self::Cancel { .. } => "cancel",
            Self::Sub { .. } => "sub",
            Self::Unsub { .. } => "unsub",
            Self::Resync { .. } => "resync",
            Self::State { .. } => "state",
            Self::Ping { .. } => "ping",
            Self::Pong { .. } => "pong",
            Self::Bye { .. } => "bye",
            Self::RootEnd { .. } => "root_end",
            Self::Invalidate { .. } => "invalidate",
            Self::Prepare { .. } => "prepare",
            Self::Vote { .. } => "vote",
            Self::Commit { .. } => "commit",
            Self::Retire { .. } => "retire",
            Self::Abort { .. } => "abort",
        }
    }

    /// The constraints the schema adds beyond types: ids and counters of at
    /// least 1, non-empty names, `state` only `false`, `again` only `true`.
    fn is_well_formed(&self) -> bool {
        let id = |n: u64| n >= 1;
        let name = |s: &str| !s.is_empty();
        match self {
            Self::Hello {
                protocol, name: n, ..
            } => protocol.is_none_or(id) && name(n),
            Self::Ack { n } => id(*n),
            Self::Hold {
                id: i,
                at,
                state,
                again,
                origin,
                token,
                ..
            } => {
                id(*i)
                    && name(at)
                    && state.is_none_or(|flag| !flag)
                    && again.is_none_or(|flag| flag)
                    && origin.as_deref().is_none_or(name)
                    && name(&token.name)
            }
            Self::Release { id: i } | Self::Cancel { id: i } => id(*i),
            Self::Shape { id: i, state, .. } => id(*i) && state.iter().all(|m| name(m)),
            Self::Gone { id: i, .. } | Self::Result { id: i, .. } => id(*i),
            Self::Call {
                id: i,
                hold,
                member,
                root,
                ..
            } => {
                id(*i)
                    && id(*hold)
                    && name(member)
                    && root
                        .as_ref()
                        .is_none_or(|r| name(&r.root_id) && r.code_version >= 1)
            }
            Self::Sub { hold } | Self::Unsub { hold } => id(*hold),
            Self::Resync { hold, m } => id(*hold) && name(m),
            Self::State { hold, m, .. } => id(*hold) && name(m),
            Self::RootEnd { root_id } => name(root_id),
            Self::Prepare {
                reload,
                code_version,
                ..
            } => id(*reload) && id(*code_version),
            Self::Vote { reload, .. } | Self::Commit { reload } | Self::Abort { reload } => {
                id(*reload)
            }
            Self::Retire { code_version } => id(*code_version),
            Self::Ping { .. } | Self::Pong { .. } | Self::Bye { .. } | Self::Invalidate { .. } => {
                true
            }
        }
    }
}

/// A frame that passes validation; `None` is a protocol violation
/// (`isFrame`).
pub fn parse_frame(value: &Value) -> Option<Frame> {
    let frame: Frame = serde_json::from_value(value.clone()).ok()?;
    frame.is_well_formed().then_some(frame)
}

/// Encode a frame as JSON.
pub fn frame_to_value(frame: &Frame) -> Value {
    serde_json::to_value(frame).unwrap_or(Value::Null)
}

/// `toWireError`: a Chord error keeps its code and reason; anything else is
/// `unavailable`.
pub fn to_wire_error(error: &ChordError) -> WireError {
    WireError {
        code: error.code,
        message: error.to_string(),
        reason: error.reason.clone(),
    }
}

/// `toWireError` for a foreign error message.
pub fn foreign_wire_error(message: impl Into<String>) -> WireError {
    WireError {
        code: ChordErrorCode::Unavailable,
        message: message.into(),
        reason: None,
    }
}

/// Strips a leading `code: ` or `code/reason: ` (lowercase letters and
/// underscores), as upstream's `/^[a-z_]+(\/[a-z_]+)?: /`.
fn strip_code_prefix(message: &str) -> &str {
    let word = |s: &str| -> usize {
        s.bytes()
            .take_while(|b| b.is_ascii_lowercase() || *b == b'_')
            .count()
    };
    let first = word(message);
    if first == 0 {
        return message;
    }
    let mut end = first;
    if message[end..].starts_with('/') {
        let second = word(&message[end + 1..]);
        if second > 0 {
            end += 1 + second;
        }
    }
    message[end..].strip_prefix(": ").unwrap_or(message)
}

/// `fromWireError`.
pub fn from_wire_error(error: &WireError) -> ChordError {
    ChordError {
        code: error.code,
        reason: error.reason.clone(),
        message: strip_code_prefix(&error.message).to_owned(),
        details: None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::runtime::errors::invalid;

    fn token() -> Value {
        json!({
            "name": "t.chat", "scope": "local", "version": 1,
            "input": {"type": "object"}, "variants": {"": {}}
        })
    }

    #[test]
    fn every_frame_kind_round_trips() {
        let frames = vec![
            json!({"t":"hello","protocol":4,"name":"a","kind":"host","codeVersion":0,"acks":true}),
            json!({"t":"ack","n":3}),
            json!({"t":"hold","id":1,"at":"server","token":token(),"input":{"a":1},"state":false}),
            json!({"t":"release","id":1}),
            json!({"t":"shape","id":1,"variant":"v","members":["m"],"contract":"abc","state":["m"]}),
            json!({"t":"gone","id":1,"error":{"code":"gone","message":"gone: x"}}),
            json!({"t":"call","id":2,"hold":1,"member":"m","args":null,"root":{"rootId":"r","codeVersion":1}}),
            json!({"t":"result","id":2,"value":null}),
            json!({"t":"cancel","id":2}),
            json!({"t":"sub","hold":1}),
            json!({"t":"unsub","hold":1}),
            json!({"t":"resync","hold":1,"m":"m"}),
            json!({"t":"state","hold":1,"m":"m","as":"ops","ops":[[["s",1]]]}),
            json!({"t":"ping","n":0}),
            json!({"t":"pong","n":0}),
            json!({"t":"bye","reason":"protocol-version 4"}),
            json!({"t":"root_end","rootId":"r"}),
            json!({"t":"invalidate","pattern":{"a":1}}),
            json!({"t":"prepare","reload":1,"codeVersion":2,"plugins":["p"],"options":{"remove":["x"],"gateDeadline":5.0}}),
            json!({"t":"vote","reload":1,"report":{"codeVersion":2,"previous":1,"changed":[],"removed":[],"prepared":[],"gated":[]}}),
            json!({"t":"commit","reload":1}),
            json!({"t":"retire","codeVersion":1}),
            json!({"t":"abort","reload":1}),
        ];
        for value in frames {
            let frame = parse_frame(&value).unwrap_or_else(|| panic!("rejected {value}"));
            assert_eq!(frame_to_value(&frame), value, "{}", frame.kind());
        }
    }

    #[test]
    fn null_payload_differs_from_absent() {
        let with_null = parse_frame(&json!({"t":"result","id":1,"value":null})).unwrap();
        let absent = parse_frame(&json!({"t":"result","id":1})).unwrap();
        assert!(matches!(
            with_null,
            Frame::Result {
                value: Some(Value::Null),
                ..
            }
        ));
        assert!(matches!(absent, Frame::Result { value: None, .. }));
    }

    #[test]
    fn violations_are_rejected() {
        for value in [
            json!({"t":"nope"}),
            json!({"t":"ack","n":0}),
            json!({"t":"release","id":0}),
            json!({"t":"hello","name":"","kind":"host","codeVersion":0}),
            json!({"t":"hello","name":"a","kind":"robot","codeVersion":0}),
            json!({"t":"hold","id":1,"at":"s","token":token(),"state":true}),
            json!({"t":"hold","id":1,"at":"s","token":token(),"again":false}),
            json!({"t":"call","id":1,"hold":1,"member":""}),
            json!({"t":"state","hold":1,"m":"m","as":"weird"}),
            json!({"t":"gone","id":1,"error":{"code":"bogus","message":"x"}}),
            json!({"t":"prepare","reload":1,"codeVersion":0,"plugins":[],"options":{}}),
            json!("hello"),
        ] {
            assert!(parse_frame(&value).is_none(), "accepted {value}");
        }
    }

    #[test]
    fn wire_errors_keep_codes_and_strip_the_prefix() {
        let wire = to_wire_error(&invalid("args", "bad thing", None));
        assert_eq!(wire.message, "invalid/args: bad thing");
        assert_eq!(wire.reason.as_deref(), Some("args"));
        let back = from_wire_error(&wire);
        assert_eq!(back.code, ChordErrorCode::Invalid);
        assert_eq!(back.message, "bad thing");
        assert_eq!(back.to_string(), "invalid/args: bad thing");
        assert_eq!(strip_code_prefix("plain message"), "plain message");
        assert_eq!(strip_code_prefix("gone: x"), "x");
        assert_eq!(strip_code_prefix("gone/why:x"), "gone/why:x");
        assert_eq!(foreign_wire_error("boom").code, ChordErrorCode::Unavailable);
    }
}
