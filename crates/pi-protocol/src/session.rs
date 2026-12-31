//! Session entry types — mirrors `packages/coding-agent/docs/session-format.md`.
//!
//! Since Stage 55 the Rust session backend (`pi-session`) persists these
//! types in the upstream TS `packages/session-backends/sqlite-node` v4
//! layout, so a file written here opens directly in the TS
//! `SqliteStorage` (and vice versa). A few variants have no 1:1 upstream
//! spelling — standalone [`SessionEntry::ToolCall`] is stored as a
//! `custom` entry and an extension's namespace is folded into the custom
//! type — see `pi-session` for the exact mapping and its documented
//! degradations.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{AssistantMessage, Message, ToolCall, ToolResult, Usage};

/// A single row in a session log.
///
/// Variants cover the same shape the TS format uses; the SQLite backend in
/// `pi-session` maps them onto the upstream v4 `entries` layout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEntry {
    /// Session header — written once at the start of a session.
    Header {
        /// Session identifier.
        id: String,
        /// Wall-clock time the session started.
        created_at: DateTime<Utc>,
        /// Pi version that produced the session.
        version: String,
    },
    /// User message.
    UserMessage(Message),
    /// Assistant message.
    AssistantMessage(AssistantMessage),
    /// Tool call (denormalised for replay).
    ToolCall(ToolCall),
    /// Tool result (denormalised for replay).
    ToolResult(ToolResult),
    /// Free-form extension entry (`pi.appendEntry("foo", payload)`).
    Extension {
        /// Extension that wrote the entry.
        extension: String,
        /// User-supplied kind label.
        kind: String,
        /// Arbitrary JSON payload.
        payload: serde_json::Value,
    },
    /// Compaction checkpoint written by `/compact`.
    ///
    /// Mirrors the `compaction` entry in
    /// `packages/coding-agent/src/core/compaction`: everything up to
    /// this point is replaced by `summary`, while `retained_tail` holds
    /// the recent messages kept verbatim. Replaying a session resets
    /// the conversation to the summary plus that tail.
    Compaction {
        /// Structured summary produced by the summarization model.
        summary: String,
        /// Recent messages kept verbatim after the summary.
        #[serde(default)]
        retained_tail: Vec<Message>,
        /// Estimated context tokens before compaction.
        tokens_before: u32,
        /// Usage reported by the summarization call, when available.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<Usage>,
        /// Extra details (read / modified file lists).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<serde_json::Value>,
    },
}

/// Model-attributed usage that does not take part in LLM context —
/// upstream's `UsageEntry` (`session-manager.ts`, `type: "usage"`).
///
/// The only producer is the cache warmer (`kind: "cache_warm"`), but `kind`
/// is an open category upstream. On the wire it is a flat `usage` entry
/// (`kind`, `provider`, `model`, `usage`, `note` beside the base fields);
/// here it travels as `SessionEntry::Extension { extension: "usage", .. }`,
/// which both session backends already write in that flat shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageEntry {
    /// Usage category, such as [`UsageEntry::CACHE_WARM`].
    pub kind: String,
    /// Provider that served the request.
    pub provider: String,
    /// Model that served the request.
    pub model: String,
    /// Reported usage.
    pub usage: Usage,
    /// Human-readable qualifier for usage notices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl UsageEntry {
    /// `kind` of a prompt-cache warming refresh.
    pub const CACHE_WARM: &'static str = "cache_warm";

    /// This usage as a session entry.
    pub fn to_entry(&self) -> SessionEntry {
        SessionEntry::Extension {
            extension: "usage".to_string(),
            kind: "usage".to_string(),
            payload: serde_json::to_value(self).unwrap_or(serde_json::Value::Null),
        }
    }

    /// Read a usage entry back from a session entry; `None` for any other
    /// entry or a payload without `kind` / `provider` / `model` / `usage`.
    pub fn from_entry(entry: &SessionEntry) -> Option<Self> {
        match entry {
            SessionEntry::Extension {
                extension, payload, ..
            } if extension == "usage" => Self::from_payload(payload),
            _ => None,
        }
    }

    /// Read a usage entry from a raw flat `usage` payload.
    pub fn from_payload(payload: &serde_json::Value) -> Option<Self> {
        serde_json::from_value(payload.clone()).ok()
    }

    /// Whether this is a cache-warming refresh.
    pub fn is_cache_warm(&self) -> bool {
        self.kind == Self::CACHE_WARM
    }
}

/// A `!cmd` / `!!cmd` run recorded in a session — upstream's
/// `BashExecutionMessage` (`core/messages.ts`).
///
/// It is stored as a `message` entry with `role: "bashExecution"`. Unless
/// [`Self::exclude_from_context`] is set (the `!!` form) it reaches the model
/// as a user message holding [`Self::context_text`], like upstream's
/// `convertToLlm`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BashExecutionMessage {
    /// The command as the user typed it (without `!`).
    pub command: String,
    /// Combined, sanitised output.
    pub output: String,
    /// Exit status; `None` when the run was cancelled or killed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// The run was aborted by the user.
    #[serde(default)]
    pub cancelled: bool,
    /// The output was truncated.
    #[serde(default)]
    pub truncated: bool,
    /// Where the full output was saved when it was truncated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_output_path: Option<String>,
    /// Milliseconds since the unix epoch (a number, as upstream).
    pub timestamp: i64,
    /// `!!`: keep the output out of the model's context.
    #[serde(default)]
    pub exclude_from_context: bool,
}

impl BashExecutionMessage {
    /// The text the model sees (`bashExecutionToText`).
    pub fn context_text(&self) -> String {
        let mut text = format!("Ran `{}`\n", self.command);
        if self.output.is_empty() {
            text.push_str("(no output)");
        } else {
            text.push_str(&format!("```\n{}\n```", self.output));
        }
        if self.cancelled {
            text.push_str("\n\n(command cancelled)");
        } else if let Some(code) = self.exit_code {
            if code != 0 {
                text.push_str(&format!("\n\nCommand exited with code {code}"));
            }
        }
        if self.truncated {
            if let Some(path) = &self.full_output_path {
                text.push_str(&format!("\n\n[Output truncated. Full output: {path}]"));
            }
        }
        text
    }

    /// The user message this run contributes to model context, or `None`
    /// for a `!!` run.
    pub fn context_message(&self) -> Option<Message> {
        if self.exclude_from_context {
            return None;
        }
        Some(Message {
            role: crate::Role::User,
            content: vec![crate::Content::text(self.context_text())],
            model: None,
        })
    }

    /// The upstream wire message: this struct plus `role: "bashExecution"`.
    pub fn to_wire_message(&self) -> serde_json::Value {
        let mut value = serde_json::to_value(self).unwrap_or(serde_json::Value::Null);
        if let Some(object) = value.as_object_mut() {
            object.insert("role".to_string(), "bashExecution".into());
            if !self.exclude_from_context {
                object.remove("excludeFromContext");
            }
        }
        value
    }

    /// Parse a wire message. A non-numeric (older ISO-string) timestamp
    /// reads as `0`.
    pub fn from_wire_message(value: &serde_json::Value) -> Option<Self> {
        if value.get("role").and_then(serde_json::Value::as_str) != Some("bashExecution") {
            return None;
        }
        let mut value = value.clone();
        if let Some(object) = value.as_object_mut() {
            let stamp = object
                .get("timestamp")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0);
            object.insert("timestamp".to_string(), stamp.into());
            // `exitCode: null` (the RPC reply spelling) means "none".
            if object
                .get("exitCode")
                .is_some_and(serde_json::Value::is_null)
            {
                object.remove("exitCode");
            }
            if object
                .get("fullOutputPath")
                .is_some_and(serde_json::Value::is_null)
            {
                object.remove("fullOutputPath");
            }
        }
        serde_json::from_value(value).ok()
    }

    /// This run as a session entry: the `message` extension the JSONL
    /// writer spells as a `bashExecution` message line.
    pub fn to_entry(&self) -> SessionEntry {
        SessionEntry::Extension {
            extension: "message".to_string(),
            kind: "bashExecution".to_string(),
            payload: self.to_wire_message(),
        }
    }

    /// Read a run back from a session entry written by [`Self::to_entry`].
    pub fn from_entry(entry: &SessionEntry) -> Option<Self> {
        match entry {
            SessionEntry::Extension {
                extension,
                kind,
                payload,
            } if extension == "message" && kind == "bashExecution" => {
                Self::from_wire_message(payload)
            }
            _ => None,
        }
    }
}
