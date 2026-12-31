//! The upstream v3 JSONL session format.
//!
//! One JSON object per line, in append order:
//!
//! ```jsonl
//! {"type":"session","version":3,"id":"…","timestamp":"…","cwd":"/repo"}
//! {"type":"message","id":"1f0c9a3e","parentId":null,"timestamp":"…","message":{…}}
//! {"type":"compaction","id":"7b2d41c0","parentId":"1f0c9a3e","timestamp":"…","summary":"…","firstKeptEntryId":"…", …}
//! {"type":"session_info","id":"c0ffee00","parentId":"7b2d41c0","timestamp":"…","name":"…"}
//! ```
//!
//! # Why the mapping is not the identity
//!
//! The port's own [`SessionEntry`] is a flat, tagged enum with no ids; the
//! upstream entry is a tree node (`id` / `parentId`) plus one payload. The
//! translation is therefore *lossy in one direction and flattening in the
//! other*, and each direction is spelled out rather than left to inference:
//!
//! * **writing**: one Rust entry becomes exactly one upstream entry (a
//!   standalone `ToolCall` becomes none: upstream keeps calls inside the
//!   assistant's `content`). `parentId` is the writer's leaf, so a `/tree`
//!   branch followed by an append attaches to the selected node.
//! * **reading**: [`to_protocol_entries`] projects the **active branch** (the
//!   path from the last entry to the root, which is how upstream's
//!   `buildSessionPath` picks it) onto the flat enum. A compaction is
//!   replayed through its `firstKeptEntryId`, and `context_edit` entries are
//!   applied, the way `buildSessionProjection` does.
//!
//! # Passthrough
//!
//! The wire types keep a raw `message` value and a flattened `extra` map, so
//! a field this build does not model (`responseId`, `durationMs`,
//! `structuredContent`, `nestedCalls`, a compaction's `systemMessage`, ...) or
//! an entry/role it has never heard of survives a read followed by a write
//! (`/fork`, `/clone`). Only the typed [`SessionEntry`] view is lossy.

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use pi_protocol::{
    AssistantMessage, BashExecutionMessage, Content, ImageContent, Message, Role, SessionEntry,
    StopReason, TextContent, ToolCall, ToolResult, Usage,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::{SessionHeader, SessionSummary, StorageKind};
use crate::session_store::iso_timestamp_now;

/// Error type for the JSONL store.
#[derive(Debug, thiserror::Error)]
pub enum JsonlError {
    /// Filesystem failure.
    #[error("io {path}: {source}")]
    Io {
        /// The file being touched.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// A line that is not valid JSON.
    #[error("{path}:{}: {message}", line + 1)]
    Parse {
        /// The file being read.
        path: PathBuf,
        /// Zero-based line number.
        line: usize,
        /// What serde said.
        message: String,
    },
    /// A structurally valid file this port cannot interpret (no header).
    #[error("{path}: not a session file (no session header)")]
    NotASession {
        /// The file being read.
        path: PathBuf,
    },
}

/// One upstream `SessionEntry` line, before it is folded into the port's
/// flat [`SessionEntry`].
///
/// A permissive struct rather than an enum: upstream has eleven entry types,
/// several with only extension-defined payloads, and the reader must survive
/// a file written by a newer build than this one instead of refusing the
/// whole session. Everything this port does not model lives in
/// [`Self::extra`] (flattened back out on write), and the message of a
/// `message` entry is kept as the raw JSON object it was.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireEntry {
    /// The `type` discriminator.
    #[serde(rename = "type")]
    pub kind: String,
    /// This entry's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The parent entry's id; written as `null` for a root, like upstream.
    #[serde(rename = "parentId", default)]
    pub parent_id: Option<String>,
    /// ISO-8601 timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    /// The raw `AgentMessage` of a `type: "message"` entry. Kept as JSON so
    /// roles and fields this build does not model are written back as read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<Value>,
    /// For `type: "session_info"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// For `type: "custom"` and `"custom_message"`: the extension-supplied
    /// entry kind.
    #[serde(
        rename = "customType",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub custom_type: Option<String>,
    /// For `type: "custom"`: the extension-supplied payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    /// For `type: "compaction"` and `"branch_summary"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// For `type: "compaction"`: the retained messages, in this port's own
    /// `Message` shape. Only written when the writer could not express the
    /// kept range as a `firstKeptEntryId` (and read from files older Rust
    /// builds wrote, which always carried it).
    #[serde(
        default,
        alias = "retainedTail",
        skip_serializing_if = "Option::is_none"
    )]
    pub retained_tail: Option<Value>,
    /// For `type: "compaction"`: the first entry kept verbatim (upstream's
    /// `firstKeptEntryId`).
    #[serde(
        rename = "firstKeptEntryId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub first_kept_entry_id: Option<String>,
    /// Every other field of the line (`tokensBefore`, `details`, `usage`,
    /// `systemMessage`, `thinkingLevel`, `provider`, `modelId`, `targetId`,
    /// `replacement`, `content`, ...), flattened back out on write.
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

impl WireEntry {
    fn bare(kind: &str, id: String, parent_id: Option<String>, timestamp: String) -> Self {
        Self {
            kind: kind.to_string(),
            id: Some(id),
            parent_id,
            timestamp: Some(timestamp),
            message: None,
            name: None,
            custom_type: None,
            data: None,
            summary: None,
            retained_tail: None,
            first_kept_entry_id: None,
            extra: HashMap::new(),
        }
    }
}

/// One content block in upstream's spelling.
///
/// [`Content`] derives `snake_case` tags, which is right for the port's own
/// payloads but wrong for this file: a conversation message is the **AI SDK**
/// shape, and upstream writes `"type":"toolCall"` there
/// (`packages/ai/src/types.ts`). The translation is explicit in both
/// directions so the on-disk block always matches the AI SDK.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum WireContent {
    /// `TextContent`.
    Text(TextContent),
    /// `ThinkingContent`.
    Thinking(pi_protocol::ThinkingContent),
    /// `ImageContent`.
    Image(ImageContent),
    /// `ToolCall`.
    ToolCall(ToolCall),
    /// A tool result nested inside a result's content list.
    ToolResult(ToolResult),
}

impl From<Content> for WireContent {
    fn from(content: Content) -> Self {
        match content {
            Content::Text(text) => Self::Text(text),
            Content::Thinking(thinking) => Self::Thinking(thinking),
            Content::Image(image) => Self::Image(image),
            Content::ToolCall(call) => Self::ToolCall(call),
            Content::ToolResult(result) => Self::ToolResult(result),
        }
    }
}

impl From<WireContent> for Content {
    fn from(content: WireContent) -> Self {
        match content {
            WireContent::Text(text) => Self::Text(text),
            WireContent::Thinking(thinking) => Self::Thinking(thinking),
            WireContent::Image(image) => Self::Image(image),
            WireContent::ToolCall(call) => Self::ToolCall(call),
            WireContent::ToolResult(result) => Self::ToolResult(result),
        }
    }
}

/// Decode upstream message content: a bare string, a block array, or a single
/// block. A block this build cannot parse is skipped rather than failing the
/// whole message (the line itself is untouched on disk).
fn blocks_from_value(value: Option<&Value>) -> Vec<Content> {
    match value {
        Some(Value::String(text)) => vec![Content::text(text.clone())],
        Some(Value::Array(items)) => items.iter().filter_map(block_from_value).collect(),
        Some(block @ Value::Object(_)) => block_from_value(block).into_iter().collect(),
        _ => Vec::new(),
    }
}

fn block_from_value(value: &Value) -> Option<Content> {
    serde_json::from_value::<WireContent>(value.clone())
        .ok()
        .map(Content::from)
}

/// Encode content blocks in upstream's spelling.
fn blocks_to_value(blocks: &[Content]) -> Value {
    Value::Array(
        blocks
            .iter()
            .cloned()
            .map(WireContent::from)
            .map(|block| serde_json::to_value(block).unwrap_or(Value::Null))
            .collect(),
    )
}

/// The wire spelling of a stop reason (`packages/ai/src/types.ts`
/// `StopReason`): `pending | stop | length | toolUse | error | aborted |
/// deferred`.
///
/// `Empty` has no upstream spelling; it is a `stop` with no content, which is
/// exactly what [`stop_reason_from_wire`] reads back.
pub fn stop_reason_to_wire(reason: StopReason) -> &'static str {
    match reason {
        StopReason::Stop | StopReason::Empty => "stop",
        StopReason::ToolUse => "toolUse",
        StopReason::MaxTokens => "length",
        StopReason::Aborted => "aborted",
        StopReason::Error => "error",
    }
}

/// Parse a stop reason, accepting upstream's names and the snake_case /
/// camelCase spellings older Rust builds wrote.
pub fn stop_reason_from_wire(value: Option<&str>) -> StopReason {
    match value {
        Some("toolUse" | "tool_use") => StopReason::ToolUse,
        Some("length" | "maxTokens" | "max_tokens") => StopReason::MaxTokens,
        Some("aborted") => StopReason::Aborted,
        Some("error") => StopReason::Error,
        Some("empty") => StopReason::Empty,
        // `stop`, and upstream's transient `pending` / `deferred`, which
        // have no finished-turn meaning here.
        _ => StopReason::Stop,
    }
}

/// Split a tool result's content list into the single block
/// [`ToolResult::content`] holds plus the extra images.
///
/// Text blocks are joined (upstream results are normally one block); with no
/// text, the first image is the primary block and the rest ride in `images`.
fn split_tool_result_content(blocks: Vec<Content>) -> (Content, Vec<ImageContent>) {
    let mut texts: Vec<String> = Vec::new();
    let mut images: Vec<ImageContent> = Vec::new();
    let mut other: Option<Content> = None;
    for block in blocks {
        match block {
            Content::Text(text) => texts.push(text.text),
            Content::Image(image) => images.push(image),
            block => {
                other.get_or_insert(block);
            }
        }
    }
    if !texts.is_empty() {
        return (Content::text(texts.join("\n")), images);
    }
    if !images.is_empty() {
        let first = images.remove(0);
        return (Content::Image(first), images);
    }
    (
        other.unwrap_or_else(|| Content::text(String::new())),
        images,
    )
}

/// Decode one upstream `AgentMessage` into the flat enum.
///
/// * `user` / `assistant` / `toolResult`: the three native variants.
/// * `custom` (and v2's `hookMessage`) and `compactionSummary`: the user
///   message upstream's `convertToLlm` turns them into.
/// * `bashExecution`: an `message` / `bashExecution` extension entry holding
///   the raw message (see [`pi_protocol::BashExecutionMessage`]).
/// * `branchSummary`: the `branch_summary` extension entry the port already
///   renders.
/// * `system` and anything else: an [`SessionEntry::Extension`] carrying the
///   raw message, so nothing is dropped and [`wire_entry_with_id`] writes it
///   back unchanged.
fn decode_message(message: &Value) -> Option<SessionEntry> {
    let role = message.get("role").and_then(Value::as_str)?;
    Some(match role {
        "user" => SessionEntry::UserMessage(Message {
            role: Role::User,
            content: blocks_from_value(message.get("content")),
            model: None,
        }),
        "assistant" => SessionEntry::AssistantMessage(AssistantMessage {
            model: message
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            content: blocks_from_value(message.get("content")),
            stop_reason: stop_reason_from_wire(message.get("stopReason").and_then(Value::as_str)),
            usage: message
                .get("usage")
                .and_then(|usage| serde_json::from_value::<Usage>(usage.clone()).ok())
                .unwrap_or_default(),
            error_message: message
                .get("errorMessage")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(str::to_string),
        }),
        "toolResult" => {
            // The tool name is not part of `ToolResult`, but it is part of
            // the wire line, so it is folded into the details the way a
            // live executor's would be — losing it would make a replayed
            // transcript render anonymous tool rows. The writer takes it
            // back out again.
            let mut details = message
                .get("details")
                .filter(|details| !details.is_null())
                .cloned();
            if let Some(name) = message.get("toolName").and_then(Value::as_str) {
                let payload = details.get_or_insert_with(|| Value::Object(Map::new()));
                if let Some(object) = payload.as_object_mut() {
                    object.insert("toolName".to_string(), Value::String(name.to_string()));
                }
            }
            let (content, images) =
                split_tool_result_content(blocks_from_value(message.get("content")));
            SessionEntry::ToolResult(ToolResult {
                tool_call_id: message
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                content: Box::new(content),
                is_error: message
                    .get("isError")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                details,
                added_tool_names: message.get("addedToolNames").and_then(Value::as_array).map(
                    |names| {
                        names
                            .iter()
                            .filter_map(|name| name.as_str().map(str::to_string))
                            .collect()
                    },
                ),
                images,
            })
        }
        "custom" | "hookMessage" => SessionEntry::UserMessage(Message {
            role: Role::User,
            content: blocks_from_value(message.get("content")),
            model: None,
        }),
        // Kept raw, so the `!!` flag and the numeric timestamp survive a
        // rewrite; `context_message` turns an included one into the user
        // message upstream's `convertToLlm` builds.
        "bashExecution" => SessionEntry::Extension {
            extension: "message".to_string(),
            kind: "bashExecution".to_string(),
            payload: message.clone(),
        },
        "compactionSummary" => {
            let summary = message
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or_default();
            SessionEntry::UserMessage(crate::compaction::summary_message(summary))
        }
        "branchSummary" => SessionEntry::Extension {
            extension: "branch_summary".to_string(),
            kind: "branch_summary".to_string(),
            payload: json!({
                "summary": message.get("summary").cloned().unwrap_or(Value::Null),
                "fromId": message.get("fromId").cloned().unwrap_or(Value::Null),
            }),
        },
        "system" => SessionEntry::Extension {
            extension: "system".to_string(),
            kind: "message".to_string(),
            payload: message.clone(),
        },
        other => SessionEntry::Extension {
            extension: "message".to_string(),
            kind: other.to_string(),
            payload: message.clone(),
        },
    })
}

/// How a `context_edit` entry changes its target.
enum Edit<'a> {
    /// `replacement: null` — the target leaves model context.
    Omit,
    /// `replacement: { content }` — only the content is replaced.
    Replace(&'a Value),
}

/// Fold the `context_edit` entries of a branch into target id → edit, the
/// later edit of a target winning (`buildSessionProjection`).
fn context_edits<'a>(path: &[&'a WireEntry]) -> HashMap<&'a str, Edit<'a>> {
    let mut edits = HashMap::new();
    for entry in path {
        if entry.kind != "context_edit" {
            continue;
        }
        let Some(target) = entry.extra.get("targetId").and_then(Value::as_str) else {
            continue;
        };
        let edit = match entry
            .extra
            .get("replacement")
            .and_then(|replacement| replacement.get("content"))
        {
            Some(content) => Edit::Replace(content),
            None => Edit::Omit,
        };
        edits.insert(target, edit);
    }
    edits
}

/// `message` with its content replaced, for the roles upstream lets an edit
/// touch (`projectContextEntry`).
fn edited_message(message: &Value, content: &Value) -> Value {
    let role = message.get("role").and_then(Value::as_str).unwrap_or("");
    if !matches!(role, "user" | "assistant" | "toolResult" | "custom") {
        return message.clone();
    }
    let content = if matches!(role, "assistant" | "toolResult") && content.is_string() {
        json!([{ "type": "text", "text": content }])
    } else {
        content.clone()
    };
    let mut edited = message.clone();
    if let Some(object) = edited.as_object_mut() {
        object.insert("content".to_string(), content);
    }
    edited
}

/// An entry's payload as upstream's flat types carry it: the line minus the
/// four base fields.
fn flat_payload(entry: &WireEntry) -> Value {
    payload_of(entry)
}

/// Whether an entry contributes messages to model context, so an omitting
/// `context_edit` applies to it.
fn contributes_to_context(kind: &str) -> bool {
    matches!(kind, "message" | "custom_message" | "branch_summary")
}

/// Decode one non-compaction entry. `None` means the entry has no flat
/// representation (a `context_edit`, which is applied rather than replayed,
/// or a `message` entry without a message).
fn decode_entry(entry: &WireEntry, edit: Option<&Edit<'_>>) -> Option<SessionEntry> {
    match entry.kind.as_str() {
        "message" => {
            let message = entry.message.as_ref()?;
            match edit {
                Some(Edit::Replace(content)) => decode_message(&edited_message(message, content)),
                _ => decode_message(message),
            }
        }
        "session_info" => entry.name.as_ref().map(|name| SessionEntry::Extension {
            extension: "session".into(),
            kind: "session_name".into(),
            payload: json!({ "name": name }),
        }),
        // Upstream's `CustomEntry` is exactly the port's
        // `SessionEntry::Extension`: the owning extension name is not part of
        // upstream's shape, and the `data` payload carries the whole entry.
        "custom" => entry
            .custom_type
            .as_ref()
            .map(|kind| SessionEntry::Extension {
                extension: "extension".into(),
                kind: kind.clone(),
                payload: entry
                    .data
                    .clone()
                    .unwrap_or_else(|| Value::Object(Map::new())),
            }),
        "custom_message" => {
            let mut payload = flat_payload(entry);
            if let (Some(Edit::Replace(content)), Some(object)) = (edit, payload.as_object_mut()) {
                object.insert("content".to_string(), (*content).clone());
            }
            Some(SessionEntry::Extension {
                extension: "custom_message".into(),
                kind: entry.custom_type.clone().unwrap_or_default(),
                payload,
            })
        }
        "branch_summary" | "label" | "model_change" | "thinking_level_change" | "usage" => {
            Some(SessionEntry::Extension {
                extension: entry.kind.clone(),
                kind: entry.kind.clone(),
                payload: flat_payload(entry),
            })
        }
        // Applied by the projection; replaying it as an entry would only add
        // a row no consumer understands.
        "context_edit" | "compaction" => None,
        // An entry type from a newer build: kept, and written back verbatim.
        other => Some(SessionEntry::Extension {
            extension: "upstream".into(),
            kind: other.to_string(),
            payload: flat_payload(entry),
        }),
    }
}

/// The context [`Message`] a flat entry contributes, mirroring what the
/// interactive and print-mode replays build from the same entries.
fn context_message(entry: &SessionEntry) -> Option<Message> {
    match entry {
        SessionEntry::UserMessage(message) => Some(message.clone()),
        SessionEntry::AssistantMessage(message) => Some(Message {
            role: Role::Assistant,
            content: message.content.clone(),
            model: Some(message.model.clone()).filter(|model| !model.is_empty()),
        }),
        SessionEntry::ToolResult(result) => Some(Message {
            role: Role::Tool,
            content: vec![Content::ToolResult(result.clone())],
            model: None,
        }),
        SessionEntry::Extension {
            extension, payload, ..
        } if extension == "custom_message" => Some(Message {
            role: Role::User,
            content: blocks_from_value(payload.get("content")),
            model: None,
        }),
        SessionEntry::Extension { .. } => {
            if let Some(bash) = BashExecutionMessage::from_entry(entry) {
                return bash.context_message();
            }
            crate::compaction::branch_summary::entry_summary(entry)
                .map(crate::compaction::branch_summary::branch_summary_message)
        }
        _ => None,
    }
}

/// The context message one wire entry contributes, for aligning a
/// compaction's retained tail with the entries it came from.
fn wire_context_message(entry: &WireEntry) -> Option<Message> {
    decode_entry(entry, None).and_then(|decoded| context_message(&decoded))
}

/// A comparable fingerprint of a message: role plus text / call ids.
///
/// Used only to find which stored entries a compaction kept, where the two
/// sides were built by different code (the live agent log versus a decode of
/// the file), so a structural `==` would be too strict.
fn message_key(message: &Message) -> String {
    let mut key = format!("{:?}", message.role);
    for block in &message.content {
        match block {
            Content::Text(text) => {
                key.push_str("|t:");
                key.push_str(&text.text);
            }
            Content::Thinking(_) => key.push_str("|k"),
            Content::Image(_) => key.push_str("|i"),
            Content::ToolCall(call) => {
                key.push_str("|c:");
                key.push_str(&call.id);
            }
            Content::ToolResult(result) => {
                key.push_str("|r:");
                key.push_str(&result.tool_call_id);
            }
        }
    }
    key
}

/// The active branch: the path from the last entry back to the root
/// (upstream `buildSessionPath` with no explicit leaf).
///
/// A file where some entry has no `id` (a pre-tree v1 session, or a
/// hand-written line) has no tree to walk, so every entry is returned in file
/// order instead.
fn active_path(entries: &[WireEntry]) -> Vec<&WireEntry> {
    if entries.iter().any(|entry| entry.id.is_none()) {
        return entries.iter().collect();
    }
    let by_id: HashMap<&str, &WireEntry> = entries
        .iter()
        .filter_map(|entry| entry.id.as_deref().map(|id| (id, entry)))
        .collect();
    let mut path: Vec<&WireEntry> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut cursor = entries.last();
    while let Some(entry) = cursor {
        let id = entry.id.as_deref().unwrap_or_default();
        if !seen.insert(id) {
            break;
        }
        path.push(entry);
        cursor = entry
            .parent_id
            .as_deref()
            .and_then(|parent| by_id.get(parent))
            .copied();
    }
    path.reverse();
    path
}

/// The model and thinking level a session was left in
/// (`getSessionContextSettings`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionSettings {
    /// The last `thinking_level_change` on the active branch.
    pub thinking_level: Option<String>,
    /// `(provider, model id)` of the last `model_change` or assistant
    /// message on the active branch.
    pub model: Option<(String, String)>,
}

/// Restore the model / thinking level from the active branch of `entries`.
pub fn session_settings(entries: &[WireEntry]) -> SessionSettings {
    let mut settings = SessionSettings::default();
    for entry in active_path(entries) {
        match entry.kind.as_str() {
            "thinking_level_change" => {
                if let Some(level) = entry.extra.get("thinkingLevel").and_then(Value::as_str) {
                    settings.thinking_level = Some(level.to_string());
                }
            }
            "model_change" => {
                let provider = entry.extra.get("provider").and_then(Value::as_str);
                let model = entry.extra.get("modelId").and_then(Value::as_str);
                if let (Some(provider), Some(model)) = (provider, model) {
                    settings.model = Some((provider.to_string(), model.to_string()));
                }
            }
            "message" => {
                let Some(message) = entry.message.as_ref() else {
                    continue;
                };
                if message.get("role").and_then(Value::as_str) != Some("assistant") {
                    continue;
                }
                let provider = message.get("provider").and_then(Value::as_str);
                let model = message.get("model").and_then(Value::as_str);
                if let (Some(provider), Some(model)) = (provider, model) {
                    settings.model = Some((provider.to_string(), model.to_string()));
                }
            }
            _ => {}
        }
    }
    settings
}

/// Read every line of a JSONL session file.
///
/// A malformed line is skipped rather than failing the read: upstream's own
/// loader does the same (`parseSessionEntryLine` returns `null` on a parse
/// error, `session-manager.ts`), and a half-written final line after a crash
/// must not make the whole session unreadable. Parse failures are counted and
/// returned so a caller *can* report them.
pub fn read_lines(
    path: &Path,
) -> Result<(Option<SessionHeader>, Vec<WireEntry>, usize), JsonlError> {
    let text = std::fs::read_to_string(path).map_err(|source| JsonlError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut parsed = parse_text(&text);
    migrate_parsed(&mut parsed);
    Ok((parsed.header, parsed.entries, parsed.skipped))
}

/// A parsed session file before / after migration.
struct ParsedFile {
    header: Option<SessionHeader>,
    /// Zero-based position of the header among the parsed lines, which is
    /// what a v1 `firstKeptEntryIndex` counts from (upstream indexes the
    /// whole `FileEntry[]`, header included).
    header_position: Option<usize>,
    entries: Vec<WireEntry>,
    skipped: usize,
    /// Whether [`migrate_parsed`] changed anything.
    migrated: bool,
}

fn parse_text(text: &str) -> ParsedFile {
    let mut parsed = ParsedFile {
        header: None,
        header_position: None,
        entries: Vec::new(),
        skipped: 0,
        migrated: false,
    };
    let mut position = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let value: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            Err(_) => {
                parsed.skipped += 1;
                continue;
            }
        };
        if value.get("type").and_then(Value::as_str) == Some("session") {
            match serde_json::from_value::<SessionHeader>(value) {
                Ok(header) => {
                    parsed.header = Some(header);
                    parsed.header_position = Some(position);
                    position += 1;
                }
                Err(_) => parsed.skipped += 1,
            }
            continue;
        }
        match serde_json::from_value::<WireEntry>(value) {
            Ok(entry) => {
                parsed.entries.push(entry);
                position += 1;
            }
            Err(_) => parsed.skipped += 1,
        }
    }
    parsed
}

/// Bring an older-version file up to [`super::SESSION_VERSION`], in memory
/// (`migrateToCurrentVersion`, `session-manager.ts`).
///
/// * v1 → v2: every entry gets an `id` and a `parentId` chaining it to the
///   previous line, and a compaction's `firstKeptEntryIndex` (an index into
///   the file's lines, header included) becomes `firstKeptEntryId`.
/// * v2 → v3: the `hookMessage` role is renamed `custom`.
///
/// A file without a header is left alone, like upstream (it is not loaded as
/// an existing session at all).
fn migrate_parsed(parsed: &mut ParsedFile) {
    let Some(header) = parsed.header.as_mut() else {
        return;
    };
    let version = header.version.unwrap_or(1);
    if version >= super::SESSION_VERSION {
        return;
    }
    if version < 2 {
        let header_position = parsed.header_position.unwrap_or(0);
        let mut ids: HashSet<String> = HashSet::new();
        let mut previous: Option<String> = None;
        for entry in parsed.entries.iter_mut() {
            let id = generate_id(&ids);
            ids.insert(id.clone());
            entry.id = Some(id.clone());
            entry.parent_id = previous.replace(id);
        }
        // Resolve indexes after every id exists. Line `i` of the file is the
        // header at `header_position`, entry `j` otherwise.
        let line_ids: Vec<Option<String>> = {
            let mut lines: Vec<Option<String>> = parsed
                .entries
                .iter()
                .map(|entry| entry.id.clone())
                .collect();
            lines.insert(header_position.min(lines.len()), None);
            lines
        };
        for entry in parsed.entries.iter_mut() {
            if entry.kind != "compaction" {
                continue;
            }
            if let Some(index) = entry.extra.remove("firstKeptEntryIndex") {
                if let Some(Some(target)) = index
                    .as_u64()
                    .and_then(|index| line_ids.get(index as usize))
                {
                    entry.first_kept_entry_id = Some(target.clone());
                }
            }
        }
    }
    for entry in parsed.entries.iter_mut() {
        if entry.kind != "message" {
            continue;
        }
        if let Some(message) = entry.message.as_mut().and_then(Value::as_object_mut) {
            if message.get("role").and_then(Value::as_str) == Some("hookMessage") {
                message.insert("role".to_string(), json!("custom"));
            }
        }
    }
    header.version = Some(super::SESSION_VERSION);
    parsed.migrated = true;
}

/// Migrate `path` to the current version and write the result back
/// (`_rewriteFile` after `migrateToCurrentVersion`). Returns whether the
/// file was rewritten. A file already at the current version, or without a
/// header, is not touched.
///
/// The rewrite goes through a sibling temp file and a rename, so a crash
/// cannot leave a half-written session.
pub fn migrate_in_place(path: &Path) -> Result<bool, JsonlError> {
    let text = std::fs::read_to_string(path).map_err(|source| JsonlError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut parsed = parse_text(&text);
    migrate_parsed(&mut parsed);
    if !parsed.migrated {
        return Ok(false);
    }
    let io_error = |source| JsonlError::Io {
        path: path.to_path_buf(),
        source,
    };
    let parse_error = |err: serde_json::Error| JsonlError::Parse {
        path: path.to_path_buf(),
        line: 0,
        message: err.to_string(),
    };
    let mut out = String::new();
    if let Some(header) = &parsed.header {
        out.push_str(&serde_json::to_string(header).map_err(parse_error)?);
        out.push('\n');
    }
    for entry in &parsed.entries {
        out.push_str(&serde_json::to_string(entry).map_err(parse_error)?);
        out.push('\n');
    }
    let mut temp = path.as_os_str().to_owned();
    temp.push(".migrating");
    let temp = PathBuf::from(temp);
    std::fs::write(&temp, out).map_err(io_error)?;
    std::fs::rename(&temp, path).map_err(|source| {
        let _ = std::fs::remove_file(&temp);
        JsonlError::Io {
            path: path.to_path_buf(),
            source,
        }
    })?;
    Ok(true)
}

/// Project a session's active branch onto the port's flat [`SessionEntry`]
/// list, in the order a replay should see it.
///
/// The result is what every resume path (`--continue`, `/resume`, RPC
/// `switch_session`, print mode) folds into a message log:
///
/// * only the branch ending at the file's last entry is returned, so a
///   `/tree` side branch is not interleaved into the conversation;
/// * a `compaction` becomes [`SessionEntry::Compaction`] whose
///   `retained_tail` is rebuilt from `firstKeptEntryId` (or taken from the
///   `retained_tail` an older Rust build wrote), so the replay resets to the
///   summary plus the kept messages exactly as upstream's
///   `buildContextEntries` does, while the pre-compaction entries stay in
///   the list for display;
/// * `context_edit` entries are applied to their targets;
/// * an assistant's tool calls stay inside its `content`. They are **not**
///   expanded into `ToolCall` entries of their own: the replay would then
///   send each call to the provider twice.
pub fn to_protocol_entries(entries: &[WireEntry]) -> Vec<SessionEntry> {
    let path = active_path(entries);
    let edits = context_edits(&path);
    let edit_of = |entry: &WireEntry| entry.id.as_deref().and_then(|id| edits.get(id));

    let decoded: Vec<Option<SessionEntry>> = path
        .iter()
        .map(|entry| {
            let edit = edit_of(entry);
            if matches!(edit, Some(Edit::Omit)) && contributes_to_context(&entry.kind) {
                return None;
            }
            decode_entry(entry, edit)
        })
        .collect();

    let mut out = Vec::new();
    for (index, entry) in path.iter().enumerate() {
        if entry.kind == "compaction" {
            out.push(compaction_entry(entry, index, &path, &decoded));
        } else if let Some(entry) = decoded[index].clone() {
            out.push(entry);
        }
    }
    out
}

/// The flat compaction entry for `path[index]`, with its retained tail
/// rebuilt from the entries between `firstKeptEntryId` and the compaction.
fn compaction_entry(
    entry: &WireEntry,
    index: usize,
    path: &[&WireEntry],
    decoded: &[Option<SessionEntry>],
) -> SessionEntry {
    let kept_from = entry.first_kept_entry_id.as_deref().and_then(|first| {
        path[..index]
            .iter()
            .position(|candidate| candidate.id.as_deref() == Some(first))
    });
    let retained_tail: Vec<Message> = match kept_from {
        Some(start) => decoded[start..index]
            .iter()
            .flatten()
            .filter(|entry| {
                !matches!(entry, SessionEntry::Extension { extension, .. } if extension == "system")
            })
            .filter_map(context_message)
            .collect(),
        None => entry
            .retained_tail
            .as_ref()
            .and_then(|tail| serde_json::from_value::<Vec<Message>>(tail.clone()).ok())
            .unwrap_or_default(),
    };
    SessionEntry::Compaction {
        summary: entry.summary.clone().unwrap_or_default(),
        retained_tail,
        tokens_before: entry
            .extra
            .get("tokensBefore")
            .and_then(Value::as_f64)
            .map(|tokens| tokens.max(0.0).min(f64::from(u32::MAX)) as u32)
            .unwrap_or(0),
        usage: entry
            .extra
            .get("usage")
            .and_then(|usage| serde_json::from_value::<Usage>(usage.clone()).ok()),
        details: entry.extra.get("details").filter(|d| !d.is_null()).cloned(),
    }
}

/// The line's payload, i.e. the object minus its four base fields.
///
/// That is what a SQLite row's `payload` column holds, so handing this to
/// `pi_session::decode_upstream_entry` means one decoder answers for both
/// backends — a second, JSONL-shaped decoder is exactly how a `label` or a
/// `compaction` would end up meaning one thing on disk and another in the
/// mirror.
pub fn payload_of(entry: &WireEntry) -> Value {
    let mut value = serde_json::to_value(entry).unwrap_or(Value::Null);
    if let Some(object) = value.as_object_mut() {
        object.remove("type");
        object.remove("id");
        object.remove("parentId");
        object.remove("timestamp");
    }
    value
}

/// One wire line as one flat [`SessionEntry`].
///
/// Decoded through `pi-session`, so a `label`, a `compaction` or a
/// `branch_summary` line means the same thing here as in a database row.
/// One line is one node: unlike [`to_protocol_entries`] the assistant's tool
/// calls are **not** expanded into entries of their own, because upstream
/// keeps them inside the assistant `content` and a `/tree` row per call
/// would be a node the TS build never shows.
pub fn to_protocol_entry(entry: &WireEntry) -> SessionEntry {
    match pi_session::decode_upstream_entry(
        &entry.kind,
        entry.custom_type.as_deref(),
        &payload_of(entry).to_string(),
    ) {
        Ok(decoded) => decoded,
        // A line this build cannot interpret still has to survive a reload:
        // the whole payload travels as an extension entry rather than the
        // line being dropped from the transcript.
        Err(_) => SessionEntry::Extension {
            extension: "unmodelled".to_string(),
            kind: entry.kind.clone(),
            payload: payload_of(entry),
        },
    }
}

/// Fold a JSONL file into the same decoded-entry view a SQLite reader
/// produces, so `/tree`, `/fork` and `--continue` cannot tell the backends
/// apart.
///
/// `seq` is the line order, which is what `entries.seq` is for an upstream
/// database row: the display order, not an identity. `parent_seq` stays
/// `None` for the same reason it does there — the parent is an id.
pub fn to_decoded_entries(entries: &[WireEntry]) -> Vec<pi_session::DecodedEntry> {
    entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let id = entry.id.clone()?;
            Some(pi_session::DecodedEntry {
                seq: index as i64 + 1,
                parent_seq: None,
                entry_id: Some(id),
                parent_entry_id: entry.parent_id.clone(),
                type_: entry.kind.clone(),
                timestamp: entry
                    .timestamp
                    .as_deref()
                    .and_then(|stamp| chrono::DateTime::parse_from_rfc3339(stamp).ok())
                    .map(|stamp| stamp.timestamp_millis())
                    .unwrap_or_else(|| chrono::Utc::now().timestamp_millis()),
                entry: to_protocol_entry(entry),
            })
        })
        .collect()
}

/// The display name recorded by the most recent `session_info` line of the
/// whole file, whichever branch it sits on (`getSessionName`).
pub fn session_name_from_wire(entries: &[WireEntry]) -> Option<String> {
    entries
        .iter()
        .rev()
        .find(|entry| entry.kind == "session_info")
        .and_then(|entry| entry.name.clone())
}

/// What a writer knows that a single [`SessionEntry`] does not.
#[derive(Default)]
struct WireContext<'a> {
    /// `toolCallId` → tool name, from the assistant messages written so far.
    tool_names: Option<&'a HashMap<String, String>>,
    /// The provider the session is running against, when the caller said.
    provider: Option<&'a str>,
    /// The API family of that provider, when the caller said.
    api: Option<&'a str>,
    /// For a compaction: the id of the first entry kept verbatim, when the
    /// retained messages could be located in the stored branch.
    first_kept_entry_id: Option<String>,
}

/// `(provider, api)` for the assistant message of `model`.
///
/// Upstream requires both on every assistant message and uses them to decide
/// whether a stored thinking block is replayable for the current model. The
/// Rust `AssistantMessage` carries only the model id, so the provider is
/// the caller's hint when given, else the first catalog provider that lists
/// the model; `"unknown"` when neither knows (which upstream treats as a
/// different model, i.e. the safe direction).
fn model_origin(
    model: &str,
    hint_provider: Option<&str>,
    hint_api: Option<&str>,
) -> (String, String) {
    let catalog = pi_ai::providers::BUILTIN_PROVIDERS;
    if let Some(provider) = hint_provider {
        let spec = catalog.iter().find(|spec| spec.id == provider);
        let api = hint_api
            .map(str::to_string)
            .or_else(|| spec.map(|spec| spec.model_api(model).api_id().to_string()))
            .unwrap_or_else(|| "unknown".to_string());
        return (provider.to_string(), api);
    }
    match catalog
        .iter()
        .find(|spec| spec.models.iter().any(|candidate| candidate.id == model))
    {
        Some(spec) => (
            spec.id.to_string(),
            spec.model_api(model).api_id().to_string(),
        ),
        None => ("unknown".to_string(), "unknown".to_string()),
    }
}

fn user_message_value(message: &Message, now_ms: i64) -> Value {
    let role = if message.role == Role::System {
        "system"
    } else {
        "user"
    };
    json!({
        "role": role,
        "content": blocks_to_value(&message.content),
        "timestamp": now_ms,
    })
}

fn assistant_message_value(
    message: &AssistantMessage,
    context: &WireContext<'_>,
    now_ms: i64,
) -> Value {
    let (provider, api) = model_origin(&message.model, context.provider, context.api);
    let mut value = json!({
        "role": "assistant",
        "content": blocks_to_value(&message.content),
        "api": api,
        "provider": provider,
        "model": message.model,
        "usage": serde_json::to_value(message.usage).unwrap_or(Value::Null),
        "stopReason": stop_reason_to_wire(message.stop_reason),
        "timestamp": now_ms,
    });
    if let Some(error) = &message.error_message {
        value["errorMessage"] = json!(error);
    }
    value
}

fn tool_result_message_value(result: &ToolResult, context: &WireContext<'_>, now_ms: i64) -> Value {
    // `toolName` rides in the details after a read (see `decode_message`);
    // take it back out so a re-write does not grow a stray details key.
    let mut details = result.details.clone();
    let mut name = None;
    if let Some(Value::Object(object)) = details.as_mut() {
        if let Some(Value::String(found)) = object.remove("toolName") {
            name = Some(found);
        }
        if object.is_empty() {
            details = None;
        }
    }
    let name = name
        .or_else(|| {
            context
                .tool_names
                .and_then(|names| names.get(&result.tool_call_id))
                .cloned()
        })
        .unwrap_or_else(|| "unknown".to_string());
    let mut content = vec![result.content.as_ref().clone()];
    content.extend(result.images.iter().cloned().map(Content::Image));
    let mut value = json!({
        "role": "toolResult",
        "toolCallId": result.tool_call_id,
        "toolName": name,
        "content": blocks_to_value(&content),
        "isError": result.is_error,
        "timestamp": now_ms,
    });
    if let Some(details) = details {
        value["details"] = details;
    }
    if let Some(names) = &result.added_tool_names {
        value["addedToolNames"] = json!(names);
    }
    value
}

/// Upstream's `AssistantMessage` object for an in-memory assistant message,
/// the same one the file holds. `provider` / `api` are the caller's hint for
/// a model the catalog does not list.
pub fn assistant_to_wire(
    message: &AssistantMessage,
    provider: Option<&str>,
    api: Option<&str>,
) -> Value {
    let context = WireContext {
        provider,
        api,
        ..WireContext::default()
    };
    assistant_message_value(message, &context, chrono::Utc::now().timestamp_millis())
}

/// Upstream's `ToolResultMessage` object for one tool result. `tool_names`
/// maps `toolCallId` to the tool's name; an unknown call is `"unknown"`.
pub fn tool_result_to_wire(result: &ToolResult, tool_names: &HashMap<String, String>) -> Value {
    let context = WireContext {
        tool_names: Some(tool_names),
        ..WireContext::default()
    };
    tool_result_message_value(result, &context, chrono::Utc::now().timestamp_millis())
}

/// Upstream's `AgentToolResult` (`{ content, details }`), the `result` of
/// `tool_execution_end` and `partialResult` of `tool_execution_update`.
pub fn tool_result_payload(result: &ToolResult) -> Value {
    let mut content = vec![result.content.as_ref().clone()];
    content.extend(result.images.iter().cloned().map(Content::Image));
    let mut value = json!({ "content": blocks_to_value(&content) });
    if let Some(details) = &result.details {
        value["details"] = details.clone();
    }
    value
}

/// Upstream's `AgentMessage` object for one in-memory [`Message`].
///
/// An assistant message carries no stop reason or usage in memory, so those
/// are the defaults (`stop`, zero usage); callers that have the full
/// [`AssistantMessage`] use [`assistant_to_wire`] instead.
pub fn message_to_wire(
    message: &Message,
    tool_names: &HashMap<String, String>,
    provider: Option<&str>,
    api: Option<&str>,
) -> Value {
    match message.role {
        Role::User | Role::System => {
            user_message_value(message, chrono::Utc::now().timestamp_millis())
        }
        Role::Assistant => assistant_to_wire(
            &AssistantMessage {
                model: message.model.clone().unwrap_or_default(),
                content: message.content.clone(),
                stop_reason: if message.content.iter().any(Content::is_tool_call) {
                    StopReason::ToolUse
                } else {
                    StopReason::Stop
                },
                usage: Usage::default(),
                error_message: None,
            },
            provider,
            api,
        ),
        Role::Tool => {
            let result = message.content.iter().find_map(|block| match block {
                Content::ToolResult(result) => Some(result),
                _ => None,
            });
            match result {
                Some(result) => tool_result_to_wire(result, tool_names),
                None => user_message_value(message, chrono::Utc::now().timestamp_millis()),
            }
        }
    }
}

/// `toolCallId` → tool name for every call in `messages`.
pub fn tool_names_of(messages: &[Message]) -> HashMap<String, String> {
    let mut names = HashMap::new();
    for message in messages {
        for block in &message.content {
            if let Content::ToolCall(call) = block {
                names.insert(call.id.clone(), call.name.clone());
            }
        }
    }
    names
}

/// The extension keys that are upstream entry types of their own, written
/// flat beside the base fields.
fn is_native_flat_type(extension: &str) -> bool {
    matches!(
        extension,
        "label"
            | "branch_summary"
            | "custom_message"
            | "model_change"
            | "thinking_level_change"
            | "usage"
            | "context_edit"
    )
}

/// The payload keys that are not part of an entry's own body.
fn is_base_key(key: &str) -> bool {
    matches!(key, "type" | "id" | "parentId" | "timestamp" | "customType")
}

fn flat_extra(payload: &Value) -> HashMap<String, Value> {
    match payload.as_object() {
        Some(object) => object
            .iter()
            .filter(|(key, _)| !is_base_key(key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        None => HashMap::new(),
    }
}

/// A raw message object for an extension entry that carries one, with the
/// `role` and `timestamp` upstream requires filled in.
fn passthrough_message(payload: &Value, role: &str, now_ms: i64) -> Value {
    let mut message = payload.clone();
    if let Some(object) = message.as_object_mut() {
        object.insert("role".to_string(), json!(role));
        object
            .entry("timestamp".to_string())
            .or_insert_with(|| json!(now_ms));
        // `bashExecution` has no `content`.
        if role != "bashExecution" {
            object
                .entry("content".to_string())
                .or_insert_with(|| json!([]));
        }
    }
    message
}

/// Flatten `entry` into upstream's wire shape. `None` for a standalone
/// `ToolCall`, which has no upstream line: the call is already inside the
/// assistant message's `content`.
fn build_wire_entry(
    entry: &SessionEntry,
    parent_id: Option<String>,
    id: String,
    context: &WireContext<'_>,
) -> Option<WireEntry> {
    let now = chrono::Utc::now();
    let now_ms = now.timestamp_millis();
    let timestamp = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut wire = WireEntry::bare("message", id.clone(), parent_id, timestamp);
    match entry {
        SessionEntry::Header { .. } => wire.kind = "session".to_string(),
        SessionEntry::UserMessage(message) => {
            wire.message = Some(user_message_value(message, now_ms));
        }
        SessionEntry::AssistantMessage(message) => {
            wire.message = Some(assistant_message_value(message, context, now_ms));
        }
        SessionEntry::ToolCall(_) => return None,
        SessionEntry::ToolResult(result) => {
            wire.message = Some(tool_result_message_value(result, context, now_ms));
        }
        SessionEntry::Extension {
            extension,
            kind,
            payload,
        } => match (extension.as_str(), kind.as_str()) {
            ("session", "session_name") => {
                wire.kind = "session_info".to_string();
                wire.name = payload
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            ("custom_message", _) => {
                wire.kind = "custom_message".to_string();
                wire.custom_type = Some(kind.clone());
                wire.extra = flat_extra(payload);
            }
            (native, _) if is_native_flat_type(native) => {
                wire.kind = native.to_string();
                wire.extra = flat_extra(payload);
            }
            ("system", "message") => {
                wire.message = Some(passthrough_message(payload, "system", now_ms));
            }
            ("message", role) if payload.is_object() => {
                wire.message = Some(passthrough_message(payload, role, now_ms));
            }
            // Entry types this port passes through verbatim.
            ("upstream" | "unmodelled", upstream_kind) => {
                wire.kind = upstream_kind.to_string();
                wire.extra = flat_extra(payload);
            }
            _ => {
                wire.kind = "custom".to_string();
                wire.custom_type = Some(kind.clone());
                wire.data = Some(payload.clone());
            }
        },
        SessionEntry::Compaction {
            summary,
            retained_tail,
            tokens_before,
            usage,
            details,
        } => {
            wire.kind = "compaction".to_string();
            wire.summary = Some(summary.clone());
            match &context.first_kept_entry_id {
                Some(first) => wire.first_kept_entry_id = Some(first.clone()),
                None => {
                    // Nothing before the compaction is kept, or the kept
                    // messages could not be matched to stored entries.
                    // Upstream's own spelling for "none kept" is the
                    // compaction's own id; the messages themselves stay in
                    // `retained_tail` so a Rust reader loses nothing.
                    wire.first_kept_entry_id = Some(id);
                    if !retained_tail.is_empty() {
                        wire.retained_tail = serde_json::to_value(retained_tail).ok();
                    }
                }
            }
            wire.extra
                .insert("tokensBefore".to_string(), json!(tokens_before));
            if let Some(usage) = usage {
                if let Ok(value) = serde_json::to_value(usage) {
                    wire.extra.insert("usage".to_string(), value);
                }
            }
            if let Some(details) = details {
                wire.extra.insert("details".to_string(), details.clone());
            }
        }
    }
    Some(wire)
}

/// Flatten a Rust entry into upstream's wire shape.
///
/// `parent_id` is the previous entry's id, which makes the file a linear
/// tree; `id` is derived from it so a re-read produces the same ids.
///
/// This is the stateless spelling, for callers that only have a cursor and
/// no view of the whole file ([`crate::rpc`]'s transcript snapshots). A
/// writer that *owns* the file uses [`JsonlWriter`], which allocates
/// collision-checked ids and knows the tool names and the branch.
pub fn to_wire_entry(entry: &SessionEntry, parent_id: &mut Option<String>) -> WireEntry {
    let previous = parent_id.clone();
    let id = next_id(&previous);
    *parent_id = Some(id.clone());
    wire_entry_with_id(entry, previous, id)
}

/// Flatten `entry` with an explicitly chosen `id` and `parent_id`, without
/// the file-level knowledge [`JsonlWriter`] adds (tool names, provider,
/// `firstKeptEntryId`).
///
/// A standalone `ToolCall` is spelled the legacy way here, as an assistant
/// message holding the call, because this stateless form feeds RPC
/// snapshots that want one wire entry per flat entry. [`JsonlWriter`] writes
/// no line for it.
pub fn wire_entry_with_id(
    entry: &SessionEntry,
    parent_id: Option<String>,
    id: String,
) -> WireEntry {
    let context = WireContext::default();
    if let SessionEntry::ToolCall(call) = entry {
        let mut wire = WireEntry::bare("message", id, parent_id, iso_timestamp_now());
        let now_ms = chrono::Utc::now().timestamp_millis();
        wire.message = Some(assistant_message_value(
            &AssistantMessage {
                model: String::new(),
                content: vec![Content::ToolCall(call.clone())],
                stop_reason: StopReason::Stop,
                usage: Usage::default(),
                error_message: None,
            },
            &context,
            now_ms,
        ));
        return wire;
    }
    build_wire_entry(entry, parent_id, id.clone(), &context)
        .unwrap_or_else(|| WireEntry::bare("message", id, None, iso_timestamp_now()))
}

/// The next sequential entry id, given the id of the previous entry.
fn next_id(previous: &Option<String>) -> String {
    match previous {
        None => "1".to_string(),
        Some(id) => (id.parse::<u64>().unwrap_or(0) + 1).to_string(),
    }
}

/// Read a Stage-4 legacy transcript: one [`SessionEntry`] per line, with no
/// session header line.
///
/// This port wrote that shape before phase 3b (`session_log::SessionLog`),
/// and it is still what the interactive TUI writes. It is *not* upstream's
/// format — upstream keys on a leading `{"type":"session"}` line — so
/// [`read_lines`] returns no header for one and the file is invisible to
/// `--continue`. Reading it here is what lets [`migrate_legacy`] upgrade it
/// instead of leaving the user with a session that silently disappeared.
pub fn read_legacy(path: &Path) -> Result<Vec<SessionEntry>, JsonlError> {
    let text = std::fs::read_to_string(path).map_err(|source| JsonlError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut entries = Vec::new();
    for (line, raw) in text.lines().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<SessionEntry>(trimmed) {
            Ok(entry) => entries.push(entry),
            Err(err) => {
                return Err(JsonlError::Parse {
                    path: path.to_path_buf(),
                    line,
                    message: err.to_string(),
                })
            }
        }
    }
    Ok(entries)
}

/// True when `path` holds a Stage-4 legacy transcript rather than an
/// upstream one.
///
/// The test is the discriminator the formats themselves disagree on: a
/// Stage-4 file's first entry is a `SessionEntry::Header`, which serialises
/// as `{"type":"header", …}`, and an upstream file's first line is
/// `{"type":"session", …}`. Anything else is not a session either way.
pub fn is_legacy(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .and_then(|line| serde_json::from_str::<Value>(line).ok())
        .and_then(|value| {
            value
                .get("type")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .as_deref()
        == Some("header")
}

/// Rewrite a Stage-4 legacy transcript into an upstream v3 session file.
///
/// Returns the new file's path. The legacy file is **not** deleted or
/// modified: it is the only copy of those turns until this succeeds, and
/// deleting a user's history on a read path is not a trade worth making.
///
/// The session id is taken from the legacy `Header` entry so `--continue`
/// and `--session <id>` keep addressing the same conversation, and the
/// timestamp comes from that header too so the migrated file sorts into the
/// position it earned rather than "now".
pub fn migrate_legacy(path: &Path) -> Result<PathBuf, JsonlError> {
    let entries = read_legacy(path)?;
    let (id, created_at, cwd) = legacy_identity(&entries);
    let header = SessionHeader {
        kind: "session".to_string(),
        version: Some(super::SESSION_VERSION),
        id,
        timestamp: created_at,
        cwd,
        parent_session: None,
    };
    let destination = path.with_file_name(super::session_file_name(
        super::StorageKind::Jsonl,
        &header.timestamp,
        &header.id,
    ));
    let mut writer = JsonlWriter::create(&destination, &header)?;
    for entry in &entries {
        // The header is now the first line; re-appending it would write a
        // second one mid-file.
        if matches!(entry, SessionEntry::Header { .. }) {
            continue;
        }
        writer.append(entry)?;
    }
    Ok(destination)
}

/// `(session id, ISO timestamp, cwd)` recovered from a legacy transcript.
///
/// The id falls back to the file stem, which is what `SessionLog` used as
/// its session id; the timestamp falls back to now only when the file has
/// no header at all, which cannot happen for a file [`is_legacy`] accepted.
fn legacy_identity(entries: &[SessionEntry]) -> (String, String, String) {
    let header = entries.iter().find_map(|entry| match entry {
        SessionEntry::Header { id, created_at, .. } => Some((id.clone(), created_at)),
        _ => None,
    });
    match header {
        Some((id, created_at)) => (
            id,
            created_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            String::new(),
        ),
        None => (
            "session".to_string(),
            super::iso_timestamp_now(),
            String::new(),
        ),
    }
}

/// Summarise a JSONL session file for a listing.
pub fn summarize(path: &Path) -> Result<SessionSummary, JsonlError> {
    let (header, entries, _) = read_lines(path)?;
    let Some(header) = header else {
        return Err(JsonlError::NotASession {
            path: path.to_path_buf(),
        });
    };
    let protocol = to_protocol_entries(&entries);
    Ok(SessionSummary {
        path: path.to_path_buf(),
        id: header.id.clone(),
        created_at: header.created_at_millis(),
        version: header.version.map(|version| version.to_string()),
        cwd: Some(header.cwd.clone()).filter(|cwd| !cwd.is_empty()),
        entry_count: protocol.len() as i64,
        name: session_name_of(&protocol),
        kind: StorageKind::Jsonl,
    })
}

/// The display name recorded by the most recent `session_info` entry.
///
/// Mirrors upstream `appendSessionInfo`: the last one wins, because that is
/// what `/name` produces when it renames a session.
pub fn session_name_of(entries: &[SessionEntry]) -> Option<String> {
    entries.iter().rev().find_map(|entry| match entry {
        SessionEntry::Extension {
            extension,
            kind,
            payload,
        } if extension == "session" && kind == "session_name" => payload
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => None,
    })
}

/// Every session in `directory`, newest first.
///
/// A file that is not a session (no header) is skipped rather than failing
/// the listing: a stray `.jsonl` in the sessions directory must not hide
/// every real session next to it.
pub fn list_sessions(directory: &Path) -> Result<Vec<SessionSummary>, JsonlError> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        // A directory that does not exist yet holds no sessions; that is a
        // normal state on a first run, not an error.
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if super::kind_of(&path) != Some(StorageKind::Jsonl) {
            continue;
        }
        if let Ok(summary) = summarize(&path) {
            out.push(summary);
        }
    }
    out.sort_by(|left, right| right.sort_key().cmp(&left.sort_key()));
    Ok(out)
}

/// The most recently created session in `directory`.
pub fn latest_session(directory: &Path) -> Result<Option<SessionSummary>, JsonlError> {
    Ok(list_sessions(directory)?.into_iter().next())
}

/// Append-only writer for one JSONL session file.
///
/// Every append is a single `write` + `flush` on an `OpenOptions` handle held
/// open for the life of the session, which is what makes a session durable
/// after a turn instead of only at quit.
pub struct JsonlWriter {
    path: PathBuf,
    file: std::fs::File,
    /// The parent of the next entry: the last entry written, or whatever
    /// [`Self::set_leaf`] moved the cursor to (`/tree`).
    last_id: Option<String>,
    /// Every id the file holds, so a fresh id can be collision-checked the
    /// way upstream's `generateId` does.
    ids: HashSet<String>,
    /// `toolCallId` → tool name, learned from the assistant messages in the
    /// file and appended since. Upstream's `toolResult` message requires the
    /// name, and the Rust `ToolResult` does not carry it.
    tool_names: HashMap<String, String>,
    /// The provider (and API family) the session is running against, for the
    /// `provider` / `api` fields of assistant messages.
    provider_hint: Option<(String, Option<String>)>,
}

/// Generate a short entry id (8 hex characters, collision-checked), like
/// upstream's `generateId`.
fn generate_id(taken: &HashSet<String>) -> String {
    for _ in 0..100 {
        let id = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        if !taken.contains(&id) {
            return id;
        }
    }
    // Upstream's own fallback if it somehow keeps colliding.
    uuid::Uuid::new_v4().to_string()
}

/// Remember the tool calls of one stored message.
fn note_tool_calls(names: &mut HashMap<String, String>, content: &Value) {
    let Some(blocks) = content.as_array() else {
        return;
    };
    for block in blocks {
        if block.get("type").and_then(Value::as_str) != Some("toolCall") {
            continue;
        }
        if let (Some(id), Some(name)) = (
            block.get("id").and_then(Value::as_str),
            block.get("name").and_then(Value::as_str),
        ) {
            names.insert(id.to_string(), name.to_string());
        }
    }
}

impl JsonlWriter {
    /// Create `path`, writing the header line.
    ///
    /// An existing file is *not* truncated: a continuation appends to it,
    /// and the cursor, the id set and the tool names are recovered from it so
    /// the parent chain stays continuous across processes.
    pub fn create(path: &Path, header: &SessionHeader) -> Result<Self, JsonlError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|source| JsonlError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
        }
        let (existing_header, existing_entries, _) = if path.exists() {
            // Appending to an older file would mix versions in one file.
            migrate_in_place(path)?;
            read_lines(path)?
        } else {
            (None, Vec::new(), 0)
        };
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|source| JsonlError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        if existing_header.is_none() {
            let line = serde_json::to_string(header).map_err(|err| JsonlError::Parse {
                path: path.to_path_buf(),
                line: 0,
                message: err.to_string(),
            })?;
            writeln!(file, "{line}").map_err(|source| JsonlError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        }
        let last_id = existing_entries
            .iter()
            .rev()
            .find_map(|entry| entry.id.clone());
        let ids = existing_entries
            .iter()
            .filter_map(|entry| entry.id.clone())
            .collect();
        let mut tool_names = HashMap::new();
        for entry in &existing_entries {
            if let Some(content) = entry.message.as_ref().and_then(|m| m.get("content")) {
                note_tool_calls(&mut tool_names, content);
            }
        }
        Ok(Self {
            path: path.to_path_buf(),
            file,
            last_id,
            ids,
            tool_names,
            provider_hint: None,
        })
    }

    /// The file being written.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Tell the writer which provider (and, optionally, API family) the
    /// session runs against, so assistant messages carry upstream's required
    /// `provider` / `api` fields. Without a hint they are derived from the
    /// built-in catalog by model id.
    pub fn set_provider_hint(&mut self, provider: Option<String>, api: Option<String>) {
        self.provider_hint = provider.map(|provider| (provider, api));
    }

    /// The id of the entry the next append will hang under.
    pub fn leaf(&self) -> Option<&str> {
        self.last_id.as_deref()
    }

    /// Find the stored entry a compaction's retained messages start at.
    ///
    /// The compaction entry only carries the messages it kept, while
    /// upstream names the first kept *entry*. The file's active branch is
    /// re-read (it is flushed on every append) and the retained messages are
    /// matched against the messages the branch's entries decode to; the
    /// latest match wins, which is the exact suffix in the normal case.
    /// `None` when there is nothing to keep or no match.
    fn first_kept_entry_for(&self, retained: &[Message]) -> Option<String> {
        if retained.is_empty() {
            return None;
        }
        let (_, entries, _) = read_lines(&self.path).ok()?;
        let by_id: HashMap<&str, &WireEntry> = entries
            .iter()
            .filter_map(|entry| entry.id.as_deref().map(|id| (id, entry)))
            .collect();
        let mut branch: Vec<&WireEntry> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut cursor = self.last_id.as_deref();
        while let Some(id) = cursor {
            let Some(entry) = by_id.get(id) else { break };
            if !seen.insert(id) {
                break;
            }
            branch.push(entry);
            cursor = entry.parent_id.as_deref();
        }
        branch.reverse();
        let messages: Vec<(&str, String)> = branch
            .iter()
            .filter_map(|entry| {
                let message = wire_context_message(entry)?;
                Some((entry.id.as_deref()?, message_key(&message)))
            })
            .collect();
        let keys: Vec<String> = retained.iter().map(message_key).collect();
        if messages.len() < keys.len() {
            return None;
        }
        (0..=messages.len() - keys.len())
            .rev()
            .find(|start| {
                keys.iter()
                    .enumerate()
                    .all(|(offset, key)| &messages[start + offset].1 == key)
            })
            .map(|start| messages[start].0.to_string())
    }

    /// Append one entry and flush it to the OS.
    ///
    /// Flushing per entry is deliberate: a session that survives only a
    /// clean exit is not a session log, it is a transcript of the last
    /// run.
    ///
    /// Returns the wire entry that was written — including the `id` the
    /// entry was given — or `None` when the entry has no upstream line (a
    /// standalone `ToolCall`: upstream keeps calls inside the assistant's
    /// `content`, and a separate assistant row would show the call twice).
    /// A caller that keeps a mirror of the transcript (`TranscriptStore`)
    /// needs exactly that entry to put in the mirror; returning it rather
    /// than re-deriving it from `to_wire_entry` is what keeps one mapping
    /// from turning into two.
    pub fn append(&mut self, entry: &SessionEntry) -> Result<Option<WireEntry>, JsonlError> {
        match entry {
            SessionEntry::ToolCall(call) => {
                self.tool_names.insert(call.id.clone(), call.name.clone());
                return Ok(None);
            }
            SessionEntry::AssistantMessage(message) => {
                for block in &message.content {
                    if let Content::ToolCall(call) = block {
                        self.tool_names.insert(call.id.clone(), call.name.clone());
                    }
                }
            }
            _ => {}
        }
        let id = generate_id(&self.ids);
        let first_kept_entry_id = match entry {
            SessionEntry::Compaction { retained_tail, .. } => {
                self.first_kept_entry_for(retained_tail)
            }
            _ => None,
        };
        let context = WireContext {
            tool_names: Some(&self.tool_names),
            provider: self
                .provider_hint
                .as_ref()
                .map(|(provider, _)| provider.as_str()),
            api: self
                .provider_hint
                .as_ref()
                .and_then(|(_, api)| api.as_deref()),
            first_kept_entry_id,
        };
        let Some(wire) = build_wire_entry(entry, self.last_id.clone(), id.clone(), &context) else {
            return Ok(None);
        };
        let line = serde_json::to_string(&wire).map_err(|err| JsonlError::Parse {
            path: self.path.clone(),
            line: 0,
            message: err.to_string(),
        })?;
        writeln!(self.file, "{line}").map_err(|source| JsonlError::Io {
            path: self.path.clone(),
            source,
        })?;
        self.file.flush().map_err(|source| JsonlError::Io {
            path: self.path.clone(),
            source,
        })?;
        // Only after the line landed: a failed write must not advance the
        // cursor onto an entry the file does not hold.
        self.ids.insert(id.clone());
        self.last_id = Some(id);
        Ok(Some(wire))
    }

    /// Repoint the parent chain at `parent_id`, or at nothing for a new root.
    ///
    /// Upstream's `SessionManager::branch`/`resetLeaf`: entries are never
    /// modified, only the pointer that decides where the *next* append
    /// attaches. A `/tree` jump or a fork that keeps writing into the same
    /// file is exactly this.
    ///
    /// Only the cursor moves: ids are random and collision-checked against
    /// every id in the file, so the next append gets a fresh one.
    pub fn set_leaf(&mut self, parent_id: Option<String>) {
        self.last_id = parent_id;
    }
}

/// Write one branch of a session into a fresh file.
///
/// Upstream's `createBranchedSession` (`session-manager.ts:1427`) is what
/// `/fork`, `/clone` and the `fork` RPC command all reduce to: take the
/// root-to-leaf path of some session, re-chain it into a file of its own and
/// point the header at the file it came from. The entries keep their own ids
/// (that is what makes the copy addressable by the same ids an extension
/// already holds) and only `parentId` is rewritten to the previous *kept*
/// entry.
///
/// Label entries are dropped and the path is re-chained across the gap, for
/// the same reason upstream drops them: a label is a node in the tree, so
/// removing one would orphan whatever followed it. The labels themselves are
/// not lost — the caller re-appends the ones whose target is on the path,
/// exactly as [`crate::session_transcript::TranscriptStore`] reconstructs
/// them from the entry stream.
///
/// `header.parent_session` is the file the branch came from, so a resumed
/// branch can say where it branched from.
pub fn write_branch(
    path: &Path,
    header: &SessionHeader,
    path_entries: &[WireEntry],
) -> Result<usize, JsonlError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|source| JsonlError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
    }
    let mut file = std::fs::File::create(path).map_err(|source| JsonlError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let line = serde_json::to_string(header).map_err(|err| JsonlError::Parse {
        path: path.to_path_buf(),
        line: 0,
        message: err.to_string(),
    })?;
    writeln!(file, "{line}").map_err(|source| JsonlError::Io {
        path: path.to_path_buf(),
        source,
    })?;

    let mut written = 0usize;
    let mut parent_id: Option<String> = None;
    // A dropped label that a compaction's `firstKeptEntryId` pointed at is
    // replaced by the next kept entry (`replacementByLabelId`).
    let mut replacement_by_label: HashMap<String, String> = HashMap::new();
    let mut pending_labels: Vec<String> = Vec::new();
    for entry in path_entries {
        if entry.kind == "label" {
            if let Some(id) = &entry.id {
                pending_labels.push(id.clone());
            }
            continue;
        }
        if let Some(id) = &entry.id {
            for label in pending_labels.drain(..) {
                replacement_by_label.insert(label, id.clone());
            }
        }
        pending_labels.clear();
        let mut copy = entry.clone();
        if copy.kind == "compaction" {
            if let Some(first) = &copy.first_kept_entry_id {
                if copy.id.as_ref() != Some(first) {
                    if let Some(replacement) = replacement_by_label.get(first) {
                        copy.first_kept_entry_id = Some(replacement.clone());
                    }
                }
            }
        }
        copy.parent_id = parent_id.clone();
        let line = serde_json::to_string(&copy).map_err(|err| JsonlError::Parse {
            path: path.to_path_buf(),
            line: 0,
            message: err.to_string(),
        })?;
        writeln!(file, "{line}").map_err(|source| JsonlError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        parent_id = copy.id.clone();
        written += 1;
    }
    file.flush().map_err(|source| JsonlError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_protocol::{StopReason, ToolCall, Usage};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pi-jsonl-store-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn a_written_session_round_trips() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("s.jsonl");
        let header = SessionHeader::new("sess-1".into(), Path::new("/repo"));
        let mut writer = JsonlWriter::create(&path, &header).expect("create");

        writer
            .append(&SessionEntry::UserMessage(Message {
                role: Role::User,
                content: vec![Content::text("hello")],
                model: None,
            }))
            .expect("append user");
        writer
            .append(&SessionEntry::AssistantMessage(AssistantMessage {
                model: "faux".into(),
                content: vec![
                    Content::text("hi"),
                    Content::ToolCall(ToolCall {
                        id: "call-1".into(),
                        name: "bash".into(),
                        arguments: serde_json::json!({ "command": "ls" }),
                    }),
                ],
                stop_reason: StopReason::ToolUse,
                usage: pi_protocol::Usage::default(),
                error_message: None,
            }))
            .expect("append assistant");
        writer
            .append(&SessionEntry::ToolResult(ToolResult {
                tool_call_id: "call-1".into(),
                content: Box::new(Content::text("a.txt")),
                is_error: false,
                ..ToolResult::default()
            }))
            .expect("append tool result");

        let (read_header, entries, skipped) = read_lines(&path).expect("read");
        assert_eq!(read_header.expect("header").id, "sess-1");
        assert_eq!(skipped, 0, "every line this port wrote must parse back");

        let protocol = to_protocol_entries(&entries);
        // The tool call stays inside the assistant's content: a separate
        // `ToolCall` entry would send it to the provider twice on replay.
        assert_eq!(protocol.len(), 3, "{protocol:?}");
        assert!(matches!(protocol[0], SessionEntry::UserMessage(_)));
        match &protocol[1] {
            SessionEntry::AssistantMessage(message) => assert!(
                message
                    .content
                    .iter()
                    .any(|block| matches!(block, Content::ToolCall(call) if call.id == "call-1")),
                "the tool call must be recoverable from the assistant's content"
            ),
            other => panic!("expected an assistant message, got {other:?}"),
        }
        assert!(
            matches!(&protocol[2], SessionEntry::ToolResult(result) if result.tool_call_id == "call-1"),
            "{protocol:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_first_line_is_the_upstream_header() {
        let dir = temp_dir("header");
        let path = dir.join("h.jsonl");
        let header = SessionHeader::new("abc".into(), Path::new("/repo"));
        JsonlWriter::create(&path, &header).expect("create");
        let text = std::fs::read_to_string(&path).expect("read back");
        let first: Value = serde_json::from_str(text.lines().next().unwrap()).expect("json");
        assert_eq!(first["type"], serde_json::json!("session"));
        assert_eq!(
            first["version"],
            serde_json::json!(super::super::SESSION_VERSION)
        );
        assert_eq!(first["id"], serde_json::json!("abc"));
        assert_eq!(first["cwd"], serde_json::json!("/repo"));
        assert!(first["timestamp"].is_string());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reopening_appends_instead_of_truncating() {
        let dir = temp_dir("reopen");
        let path = dir.join("r.jsonl");
        let header = SessionHeader::new("abc".into(), Path::new("/repo"));
        {
            let mut writer = JsonlWriter::create(&path, &header).expect("create");
            writer
                .append(&SessionEntry::UserMessage(Message {
                    role: Role::User,
                    content: vec![Content::text("one")],
                    model: None,
                }))
                .expect("append");
        }
        {
            let mut writer = JsonlWriter::create(&path, &header).expect("reopen");
            writer
                .append(&SessionEntry::UserMessage(Message {
                    role: Role::User,
                    content: vec![Content::text("two")],
                    model: None,
                }))
                .expect("append");
        }
        let (_, entries, _) = read_lines(&path).expect("read");
        assert_eq!(entries.len(), 2, "the first message must survive");
        // The id chain continues rather than restarting, so `parentId`
        // still forms a tree.
        assert_eq!(entries[1].parent_id, entries[0].id);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A branch re-points `parentId` backwards; the next id must still be
    /// fresh. Deriving it from the parent would re-issue an id the file
    /// already holds, and `/tree` would then read a second root as the
    /// first's child — or lose the branch entirely.
    #[test]
    fn an_append_after_a_branch_gets_a_fresh_id() {
        let dir = temp_dir("branch-id");
        let path = dir.join("b.jsonl");
        let header = SessionHeader::new("abc".into(), Path::new("/repo"));
        let mut writer = JsonlWriter::create(&path, &header).expect("create");
        let user = |text: &str| {
            SessionEntry::UserMessage(Message {
                role: Role::User,
                content: vec![Content::text(text)],
                model: None,
            })
        };
        let one = writer.append(&user("one")).expect("one").expect("written");
        writer.append(&user("two")).expect("two");
        // Branch back onto the first entry and append: the new entry hangs
        // under it and gets an id the file does not already hold.
        writer.set_leaf(one.id.clone());
        let branched = writer
            .append(&user("one-b"))
            .expect("branched")
            .expect("written");
        assert_eq!(branched.parent_id, one.id);

        let (_, entries, _) = read_lines(&path).expect("read");
        let ids: Vec<&str> = entries
            .iter()
            .filter_map(|entry| entry.id.as_deref())
            .collect();
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), ids.len(), "ids must not collide: {ids:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_malformed_line_is_skipped_not_fatal() {
        let dir = temp_dir("malformed");
        let path = dir.join("m.jsonl");
        {
            let header = SessionHeader::new("abc".into(), Path::new("/repo"));
            JsonlWriter::create(&path, &header).expect("create");
        }
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("append");
        writeln!(file, "{{ not json").expect("write junk");
        writeln!(
            file,
            "{}",
            serde_json::json!({"type": "message", "id": "1", "timestamp": "2026-01-01T00:00:00.000Z",
                               "message": {"role": "user", "content": [{"type": "text", "text": "ok"}]}})
        )
        .expect("write good line");

        let (header, entries, skipped) = read_lines(&path).expect("read");
        assert!(header.is_some());
        assert_eq!(entries.len(), 1, "the good line must still be read");
        assert_eq!(skipped, 1, "the junk line is counted, not fatal");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn listing_sorts_newest_first_and_ignores_non_sessions() {
        let dir = temp_dir("listing");
        for (name, id) in [("a.jsonl", "old"), ("b.jsonl", "new")] {
            let mut writer = JsonlWriter::create(
                &dir.join(name),
                &SessionHeader::new(id.into(), Path::new("/repo")),
            )
            .expect("create");
            writer
                .append(&SessionEntry::UserMessage(Message {
                    role: Role::User,
                    content: vec![Content::text(id)],
                    model: None,
                }))
                .expect("append");
        }
        // A file with no header must not hide the real sessions.
        std::fs::write(dir.join("stray.jsonl"), b"{\"type\":\"message\"}\n").expect("write stray");

        let summaries = list_sessions(&dir).expect("list");
        assert_eq!(summaries.len(), 2, "{summaries:?}");
        assert!(
            summaries[0].created_at >= summaries[1].created_at,
            "newest first: {summaries:?}"
        );
        assert!(summaries.iter().all(|s| s.kind == StorageKind::Jsonl));
        // Two sessions created back to back can share a millisecond, so
        // the newest-first *order* is asserted above but the exact winner
        // is not: what matters here is that a latest exists.
        assert!(latest_session(&dir).expect("latest").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_session_name_survives_the_round_trip() {
        let dir = temp_dir("name");
        let path = dir.join("n.jsonl");
        let mut writer =
            JsonlWriter::create(&path, &SessionHeader::new("abc".into(), Path::new("/repo")))
                .expect("create");
        writer
            .append(&SessionEntry::Extension {
                extension: "session".into(),
                kind: "session_name".into(),
                payload: serde_json::json!({ "name": "my session" }),
            })
            .expect("append name");
        let summary = summarize(&path).expect("summarize");
        assert_eq!(summary.name.as_deref(), Some("my session"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stage4_transcript_is_recognised_and_upgraded_in_place() {
        // The interactive TUI still writes Stage-4 JSONL (`SessionLog`:
        // one `SessionEntry` per line, no header). If `--continue` cannot
        // see it, every session recorded that way silently disappears.
        let dir = temp_dir("legacy");
        let path = dir.join("legacy.jsonl");
        let body = [
            serde_json::to_string(&SessionEntry::Header {
                id: "legacy-1".into(),
                created_at: chrono::DateTime::parse_from_rfc3339("2026-01-02T03:04:05.000Z")
                    .expect("stamp")
                    .with_timezone(&chrono::Utc),
                version: "0.0.1".into(),
            })
            .expect("header json"),
            serde_json::to_string(&SessionEntry::UserMessage(Message {
                role: Role::User,
                content: vec![Content::text("old prompt")],
                model: None,
            }))
            .expect("user json"),
            serde_json::to_string(&SessionEntry::AssistantMessage(AssistantMessage {
                model: "faux".into(),
                content: vec![Content::text("old reply")],
                stop_reason: StopReason::Stop,
                usage: Usage::default(),
                error_message: None,
            }))
            .expect("assistant json"),
        ]
        .join("\n");
        std::fs::write(&path, format!("{body}\n")).expect("write legacy");

        assert!(is_legacy(&path), "a Stage-4 file must be detected");
        assert!(
            !is_legacy(&dir.join("missing.jsonl")),
            "a missing file is not legacy"
        );

        // Upstream's reader must *not* accept it: that is what makes this
        // the migration path rather than a format the store already reads.
        assert!(
            read_lines(&path).expect("read").0.is_none(),
            "a Stage-4 file has no upstream header"
        );

        let migrated = migrate_legacy(&path).expect("migrate");
        assert_ne!(migrated, path, "migration must write a new file");
        assert!(path.exists(), "the legacy file must be preserved");

        let (header, entries, skipped) = read_lines(&migrated).expect("read migrated");
        assert_eq!(skipped, 0, "{entries:?}");
        let header = header.expect("migrated file has a header");
        assert_eq!(header.id, "legacy-1", "the id must survive migration");
        assert_eq!(header.version, Some(super::super::SESSION_VERSION));
        assert_eq!(header.timestamp, "2026-01-02T03:04:05.000Z");

        let protocol = to_protocol_entries(&entries);
        assert_eq!(protocol.len(), 2, "{protocol:?}");
        assert!(matches!(protocol[0], SessionEntry::UserMessage(_)));
        assert!(matches!(protocol[1], SessionEntry::AssistantMessage(_)));
        assert!(
            !protocol
                .iter()
                .any(|entry| matches!(entry, SessionEntry::Header { .. })),
            "the legacy header must not be re-appended as an entry"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_upstream_transcript_is_not_mistaken_for_a_legacy_one() {
        let dir = temp_dir("not-legacy");
        let path = dir.join("u.jsonl");
        JsonlWriter::create(&path, &SessionHeader::new("s1".into(), Path::new("/repo")))
            .expect("create");
        assert!(
            !is_legacy(&path),
            "an upstream file must never be rewritten as a legacy one"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_user_turn_written_as_a_bare_string_still_reads() {
        // Upstream types `UserMessage.content` as `string | Content[]`, and
        // a session written by the TypeScript build uses the string form
        // freely. Rejecting it would drop the turn silently, because
        // `read_lines` skips unparseable lines by design.
        let dir = temp_dir("user-string");
        let path = dir.join("u.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"session","version":3,"id":"u1","timestamp":"2026-10-13T07:55:12.345Z","cwd":"/repo"}"#,
                "\n",
                r#"{"type":"message","id":"1","parentId":null,"timestamp":"2026-10-13T07:55:13.000Z","message":{"role":"user","content":"hello"}}"#,
                "\n",
            ),
        )
        .expect("write");

        let (_, wire, skipped) = read_lines(&path).expect("read");
        assert_eq!(skipped, 0, "the string form must not be skipped: {wire:?}");
        let entries = to_protocol_entries(&wire);
        assert_eq!(entries.len(), 1, "{entries:?}");
        match &entries[0] {
            SessionEntry::UserMessage(message) => {
                assert_eq!(message.content, vec![Content::text("hello")]);
            }
            other => panic!("expected a user message, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_array_user_turn_keeps_its_blocks_and_its_images() {
        let dir = temp_dir("user-array");
        let path = dir.join("u.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"session","version":3,"id":"u2","timestamp":"2026-10-13T07:55:12.345Z","cwd":"/repo"}"#,
                "\n",
                r#"{"type":"message","id":"1","parentId":null,"timestamp":"2026-10-13T07:55:13.000Z","message":{"role":"user","content":[{"type":"text","text":"look"},{"type":"image","mimeType":"image/png","data":"AA=="}]}}"#,
                "\n",
            ),
        )
        .expect("write");

        let (_, wire, skipped) = read_lines(&path).expect("read");
        assert_eq!(skipped, 0, "{wire:?}");
        let entries = to_protocol_entries(&wire);
        assert_eq!(entries.len(), 1, "{entries:?}");
        match &entries[0] {
            SessionEntry::UserMessage(message) => {
                assert_eq!(message.content.len(), 2, "{:?}", message.content);
                assert_eq!(message.content[0], Content::text("look"));
                assert!(matches!(message.content[1], Content::Image(_)));
            }
            other => panic!("expected a user message, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn user_entry(text: &str) -> SessionEntry {
        SessionEntry::UserMessage(Message {
            role: Role::User,
            content: vec![Content::text(text)],
            model: None,
        })
    }

    fn lines_of(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .expect("read")
            .lines()
            .map(|line| serde_json::from_str(line).expect("json line"))
            .collect()
    }

    /// Upstream requires `toolName` and a millisecond `timestamp` on every
    /// message, and `api` / `provider` on an assistant message.
    #[test]
    fn written_messages_carry_the_fields_upstream_requires() {
        let dir = temp_dir("required-fields");
        let path = dir.join("f.jsonl");
        let mut writer =
            JsonlWriter::create(&path, &SessionHeader::new("f".into(), Path::new("/repo")))
                .expect("create");
        writer.set_provider_hint(Some("anthropic".into()), None);
        writer.append(&user_entry("hi")).expect("user");
        writer
            .append(&SessionEntry::AssistantMessage(AssistantMessage {
                model: "claude-sonnet-4-5".into(),
                content: vec![Content::ToolCall(ToolCall {
                    id: "call-1".into(),
                    name: "bash".into(),
                    arguments: serde_json::json!({}),
                })],
                stop_reason: StopReason::MaxTokens,
                usage: Usage::default(),
                error_message: None,
            }))
            .expect("assistant");
        writer
            .append(&SessionEntry::ToolResult(ToolResult {
                tool_call_id: "call-1".into(),
                content: Box::new(Content::text("ok")),
                ..ToolResult::default()
            }))
            .expect("tool result");

        let lines = lines_of(&path);
        assert!(lines[1]["message"]["timestamp"].is_i64());
        let assistant = &lines[2]["message"];
        assert_eq!(assistant["provider"], "anthropic");
        assert_eq!(assistant["api"], "anthropic-messages");
        assert_eq!(assistant["stopReason"], "length");
        assert!(assistant["timestamp"].is_i64());
        let result = &lines[3]["message"];
        assert_eq!(result["toolName"], "bash");
        assert!(result["timestamp"].is_i64());
        let id = lines[3]["id"].as_str().expect("id");
        assert_eq!(id.len(), 8, "8-hex ids like upstream's generateId: {id}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_reasons_use_the_upstream_spellings() {
        for (reason, wire) in [
            (StopReason::Stop, "stop"),
            (StopReason::ToolUse, "toolUse"),
            (StopReason::MaxTokens, "length"),
            (StopReason::Aborted, "aborted"),
            (StopReason::Error, "error"),
        ] {
            assert_eq!(stop_reason_to_wire(reason), wire);
            assert_eq!(stop_reason_from_wire(Some(wire)), reason);
        }
        assert_eq!(stop_reason_to_wire(StopReason::Empty), "stop");
        assert_eq!(stop_reason_from_wire(Some("tool_use")), StopReason::ToolUse);
        assert_eq!(
            stop_reason_from_wire(Some("max_tokens")),
            StopReason::MaxTokens
        );
    }

    /// A compaction names the first kept entry, as upstream's
    /// `buildContextEntries` needs, and a replay rebuilds the tail from it.
    #[test]
    fn a_compaction_writes_first_kept_entry_id() {
        let dir = temp_dir("first-kept");
        let path = dir.join("c.jsonl");
        let mut writer =
            JsonlWriter::create(&path, &SessionHeader::new("c".into(), Path::new("/repo")))
                .expect("create");
        writer.append(&user_entry("old")).expect("old");
        let kept = writer
            .append(&user_entry("kept"))
            .expect("kept")
            .expect("w");
        writer.append(&user_entry("newest")).expect("newest");
        let tail = |text: &str| Message {
            role: Role::User,
            content: vec![Content::text(text)],
            model: None,
        };
        writer
            .append(&SessionEntry::Compaction {
                summary: "earlier".into(),
                retained_tail: vec![tail("kept"), tail("newest")],
                tokens_before: 100,
                usage: None,
                details: None,
            })
            .expect("compaction");
        writer.append(&user_entry("after")).expect("after");

        let lines = lines_of(&path);
        assert_eq!(lines[4]["type"], "compaction");
        assert_eq!(lines[4]["firstKeptEntryId"], serde_json::json!(kept.id));
        assert_eq!(lines[4]["tokensBefore"], 100);

        let (_, wire, _) = read_lines(&path).expect("read");
        let protocol = to_protocol_entries(&wire);
        let compaction = protocol
            .iter()
            .find_map(|entry| match entry {
                SessionEntry::Compaction { retained_tail, .. } => Some(retained_tail),
                _ => None,
            })
            .expect("compaction entry");
        assert_eq!(compaction.len(), 2, "{protocol:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A TS-written compaction has `firstKeptEntryId` and no tail; the
    /// side branch must not leak into the replay either.
    #[test]
    fn an_upstream_compaction_and_system_message_replay() {
        let dir = temp_dir("upstream-read");
        let path = dir.join("u.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"session","version":3,"id":"u","timestamp":"2026-10-13T07:55:12.345Z","cwd":"/repo"}"#, "\n",
                r#"{"type":"message","id":"a1","parentId":null,"timestamp":"2026-10-13T07:55:13.000Z","message":{"role":"system","content":"prompt","toolsAdded":[],"timestamp":1}}"#, "\n",
                r#"{"type":"message","id":"a2","parentId":"a1","timestamp":"2026-10-13T07:55:14.000Z","message":{"role":"user","content":"one","timestamp":2}}"#, "\n",
                r#"{"type":"message","id":"a3","parentId":"a2","timestamp":"2026-10-13T07:55:15.000Z","message":{"role":"user","content":"two","timestamp":3}}"#, "\n",
                r#"{"type":"message","id":"side","parentId":"a2","timestamp":"2026-10-13T07:55:15.500Z","message":{"role":"user","content":"abandoned","timestamp":3}}"#, "\n",
                r#"{"type":"message","id":"a4","parentId":"a2","timestamp":"2026-10-13T07:55:16.000Z","message":{"role":"user","content":"three","timestamp":4}}"#, "\n",
                r#"{"type":"compaction","id":"a5","parentId":"a4","timestamp":"2026-10-13T07:55:17.000Z","summary":"sum","firstKeptEntryId":"a4","tokensBefore":42}"#, "\n",
                r#"{"type":"context_edit","id":"a6","parentId":"a5","timestamp":"2026-10-13T07:55:18.000Z","targetId":"a4","replacement":null}"#, "\n",
                r#"{"type":"message","id":"a7","parentId":"a6","timestamp":"2026-10-13T07:55:19.000Z","message":{"role":"custom","customType":"x","content":"note","display":true,"timestamp":5}}"#, "\n",
            ),
        )
        .expect("write");
        let (_, wire, skipped) = read_lines(&path).expect("read");
        assert_eq!(skipped, 0);
        let protocol = to_protocol_entries(&wire);
        assert!(
            !protocol.iter().any(|entry| matches!(
                entry,
                SessionEntry::UserMessage(m) if m.content == vec![Content::text("abandoned")]
            )),
            "side branch must not replay: {protocol:?}"
        );
        // The omitted target is gone from the replay; the compaction is not.
        assert!(!protocol.iter().any(|entry| matches!(
            entry,
            SessionEntry::UserMessage(m) if m.content == vec![Content::text("three")]
        )));
        assert!(protocol.iter().any(|entry| matches!(
            entry,
            SessionEntry::Compaction {
                tokens_before: 42,
                ..
            }
        )));
        assert!(protocol.iter().any(|entry| matches!(
            entry,
            SessionEntry::Extension { extension, .. } if extension == "system"
        )));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Fields this build does not model survive a copy.
    #[test]
    fn unknown_fields_and_entries_survive_a_round_trip() {
        let line = r#"{"type":"message","id":"x1","parentId":null,"timestamp":"2026-10-13T07:55:13.000Z","message":{"role":"assistant","content":[],"responseId":"r1","durationMs":12,"api":"a","provider":"p","model":"m","usage":{},"stopReason":"stop","timestamp":1},"futureField":{"k":1}}"#;
        let entry: WireEntry = serde_json::from_str(line).expect("parse");
        let back = serde_json::to_value(&entry).expect("serialize");
        assert_eq!(back["message"]["responseId"], "r1");
        assert_eq!(back["message"]["durationMs"], 12);
        assert_eq!(back["futureField"]["k"], 1);
    }

    #[test]
    fn model_and_thinking_changes_round_trip_and_restore() {
        let dir = temp_dir("settings");
        let path = dir.join("s.jsonl");
        let mut writer =
            JsonlWriter::create(&path, &SessionHeader::new("s".into(), Path::new("/repo")))
                .expect("create");
        writer
            .append(&SessionEntry::Extension {
                extension: "model_change".into(),
                kind: "model_change".into(),
                payload: serde_json::json!({"provider": "openai", "modelId": "gpt-5"}),
            })
            .expect("model");
        writer
            .append(&SessionEntry::Extension {
                extension: "thinking_level_change".into(),
                kind: "thinking_level_change".into(),
                payload: serde_json::json!({"thinkingLevel": "high"}),
            })
            .expect("thinking");
        let lines = lines_of(&path);
        assert_eq!(lines[1]["type"], "model_change");
        assert_eq!(lines[1]["modelId"], "gpt-5");
        assert_eq!(lines[2]["type"], "thinking_level_change");
        assert_eq!(lines[2]["thinkingLevel"], "high");
        let (_, wire, _) = read_lines(&path).expect("read");
        let settings = session_settings(&wire);
        assert_eq!(settings.thinking_level.as_deref(), Some("high"));
        assert_eq!(
            settings.model,
            Some(("openai".to_string(), "gpt-5".to_string()))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A cache-warming refresh is upstream's flat `usage` entry (`kind:
    /// "cache_warm"`), and the cache scan reads it and the assistant message
    /// back from the stored rows.
    #[test]
    fn a_cache_warm_entry_is_a_flat_usage_line_the_cache_scan_reads() {
        use crate::cache_stats::{cache_entries, CacheEntry};
        let dir = temp_dir("cache-warm");
        let path = dir.join("w.jsonl");
        let mut writer =
            JsonlWriter::create(&path, &SessionHeader::new("w".into(), Path::new("/repo")))
                .expect("create");
        writer.set_provider_hint(Some("anthropic".into()), None);
        let usage = Usage {
            input: 10,
            cache_read: 5000,
            ..Usage::default()
        };
        writer
            .append(&SessionEntry::AssistantMessage(AssistantMessage {
                model: "claude-sonnet-4-5".into(),
                content: vec![],
                stop_reason: StopReason::Stop,
                usage,
                error_message: None,
            }))
            .expect("assistant");
        writer
            .append(
                &pi_protocol::UsageEntry {
                    kind: pi_protocol::UsageEntry::CACHE_WARM.into(),
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4-5".into(),
                    usage,
                    note: Some("extension override".into()),
                }
                .to_entry(),
            )
            .expect("usage");

        let lines = lines_of(&path);
        assert_eq!(lines[2]["type"], "usage");
        assert_eq!(lines[2]["kind"], "cache_warm");
        assert_eq!(lines[2]["provider"], "anthropic");
        assert_eq!(lines[2]["note"], "extension override");
        assert_eq!(lines[2]["usage"]["cacheRead"], 5000);

        let (_, wire, _) = read_lines(&path).expect("read");
        let payloads: Vec<_> = wire.iter().map(payload_of).collect();
        let entries = cache_entries(
            wire.iter()
                .zip(&payloads)
                .map(|(entry, payload)| (entry.kind.as_str(), payload, 1_i64)),
        );
        assert_eq!(entries.len(), 2);
        assert!(
            matches!(&entries[0], CacheEntry::Assistant(turn) if turn.provider == "anthropic"
            && turn.usage.cache_read == 5000 && turn.timestamp_ms > 1)
        );
        assert!(matches!(&entries[1], CacheEntry::Warm(turn) if turn.model == "claude-sonnet-4-5"));
        // The decoded flat entry reads back as the same usage entry.
        let decoded = to_protocol_entry(&wire[1]);
        assert_eq!(
            pi_protocol::UsageEntry::from_entry(&decoded).map(|entry| entry.usage),
            Some(usage)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A standalone tool call has no upstream line.
    #[test]
    fn a_standalone_tool_call_writes_no_line() {
        let dir = temp_dir("tool-call");
        let path = dir.join("t.jsonl");
        let mut writer =
            JsonlWriter::create(&path, &SessionHeader::new("t".into(), Path::new("/repo")))
                .expect("create");
        let written = writer
            .append(&SessionEntry::ToolCall(ToolCall {
                id: "c".into(),
                name: "bash".into(),
                arguments: serde_json::json!({}),
            }))
            .expect("append");
        assert!(written.is_none());
        assert_eq!(lines_of(&path).len(), 1, "only the header");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_v1_file_is_migrated_and_written_back() {
        let dir = temp_dir("migrate-v1");
        let path = dir.join("v1.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"session","id":"old","timestamp":"2025-01-01T00:00:00.000Z","cwd":"/r"}"#, "\n",
                r#"{"type":"message","timestamp":"2025-01-01T00:00:01.000Z","message":{"role":"user","content":"a","timestamp":1}}"#, "\n",
                r#"{"type":"message","timestamp":"2025-01-01T00:00:02.000Z","message":{"role":"hookMessage","customType":"x","content":"h","display":true,"timestamp":2}}"#, "\n",
                r#"{"type":"compaction","timestamp":"2025-01-01T00:00:03.000Z","summary":"s","firstKeptEntryIndex":2,"tokensBefore":9}"#, "\n",
            ),
        )
        .expect("write");

        assert!(migrate_in_place(&path).expect("migrate"));
        assert!(!migrate_in_place(&path).expect("second run"), "idempotent");

        let (header, entries, skipped) = read_lines(&path).expect("read");
        assert_eq!(skipped, 0);
        assert_eq!(header.expect("header").version, Some(3));
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].parent_id, None);
        assert_eq!(entries[1].parent_id, entries[0].id);
        assert_eq!(entries[2].parent_id, entries[1].id);
        // Index 2 counts the header line: the second entry.
        assert_eq!(entries[2].first_kept_entry_id, entries[1].id);
        assert!(!entries[2].extra.contains_key("firstKeptEntryIndex"));
        let role = entries[1].message.as_ref().unwrap()["role"].clone();
        assert_eq!(role, serde_json::json!("custom"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_branch_remaps_a_first_kept_id_that_pointed_at_a_dropped_label() {
        let dir = temp_dir("branch-remap");
        let path = dir.join("b.jsonl");
        let header = SessionHeader::new("b".into(), Path::new("/r"));
        let mk = |kind: &str, id: &str, parent: Option<&str>| {
            WireEntry::bare(
                kind,
                id.to_string(),
                parent.map(str::to_string),
                "2026-01-01T00:00:00.000Z".to_string(),
            )
        };
        let mut compaction = mk("compaction", "c", Some("m"));
        compaction.summary = Some("s".into());
        compaction.first_kept_entry_id = Some("l".into());
        let entries = vec![
            mk("message", "u", None),
            mk("label", "l", Some("u")),
            {
                let mut message = mk("message", "m", Some("l"));
                message.message =
                    Some(serde_json::json!({"role":"user","content":"x","timestamp":1}));
                message
            },
            compaction,
        ];
        write_branch(&path, &header, &entries).expect("write");
        let (_, written, _) = read_lines(&path).expect("read");
        let kept = written.iter().find(|e| e.kind == "compaction").unwrap();
        assert_eq!(kept.first_kept_entry_id.as_deref(), Some("m"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bash_execution_round_trips_with_a_numeric_timestamp() {
        let dir = temp_dir("bash-exec");
        let path = dir.join("x.jsonl");
        let header = SessionHeader::new("x".into(), Path::new("/r"));
        let mut writer = JsonlWriter::create(&path, &header).expect("create");
        for excluded in [false, true] {
            let bash = BashExecutionMessage {
                command: "ls".into(),
                output: "a".into(),
                exit_code: Some(0),
                cancelled: false,
                truncated: false,
                full_output_path: None,
                timestamp: 1_700_000_000_000,
                exclude_from_context: excluded,
            };
            writer.append(&bash.to_entry()).expect("append");
        }
        let text = std::fs::read_to_string(&path).expect("read");
        let line: Value = serde_json::from_str(text.lines().nth(1).unwrap()).unwrap();
        assert_eq!(line["message"]["role"], json!("bashExecution"));
        assert_eq!(line["message"]["timestamp"], json!(1_700_000_000_000_i64));
        assert!(line["message"].get("content").is_none());

        let (_, wire, _) = read_lines(&path).expect("read");
        let protocol = to_protocol_entries(&wire);
        assert_eq!(protocol.len(), 2);
        let first = BashExecutionMessage::from_entry(&protocol[0]).expect("bash");
        assert!(!first.exclude_from_context);
        assert!(first.context_message().is_some());
        let second = BashExecutionMessage::from_entry(&protocol[1]).expect("bash");
        assert!(second.exclude_from_context);
        // Only the included run reaches the model.
        let messages = crate::session_store::entries_to_messages(&protocol);
        assert_eq!(messages.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
