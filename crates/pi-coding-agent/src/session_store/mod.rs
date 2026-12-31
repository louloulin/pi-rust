//! Session storage backends.
//!
//! # Why there are two
//!
//! The port grew a SQLite backend (`pi-session`) and made it the default,
//! writing `~/.pi/sessions/<id>.sqlite`. Upstream pi writes
//! `~/.pi/agent/sessions/--<encoded-cwd>--/<ISO>_<uuid>.jsonl`. Those two
//! layouts are not interchangeable: a session recorded by one build is
//! invisible to the other, `--continue` finds nothing, and any tooling that
//! reads the upstream directory sees an empty tree.
//!
//! So the *default* is now JSONL in upstream's exact layout, and SQLite
//! stays available behind `--storage sqlite` for the code paths that still
//! want it. [`StorageKind`] is the single place that decision is spelled.
//!
//! # File layout
//!
//! ```text
//! ~/.pi/agent/sessions/--Users-ada-src-pi--
//!     2026-10-13T07-55-12-345Z_1f0c9a3e-....jsonl
//! ```
//!
//! The first line is the upstream `SessionHeader`
//! (`packages/coding-agent/src/core/session-manager.ts:32`); the rest are
//! v3 `SessionEntry` objects. [`jsonl`] owns the encode / decode so the
//! on-disk contract lives in one file.

pub mod jsonl;
pub mod sqlite;

use std::fmt;
use std::path::{Path, PathBuf};

use pi_protocol::SessionEntry;
use serde::{Deserialize, Serialize};

/// The on-disk session backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StorageKind {
    /// Upstream's append-only JSONL. The default, and the only layout the
    /// TypeScript build can read.
    #[default]
    Jsonl,
    /// The `pi-session` SQLite database.
    Sqlite,
}

impl StorageKind {
    /// The value accepted by `--storage`.
    pub fn as_str(self) -> &'static str {
        match self {
            StorageKind::Jsonl => "jsonl",
            StorageKind::Sqlite => "sqlite",
        }
    }

    /// Parse a `--storage` value.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "jsonl" | "json" => Some(StorageKind::Jsonl),
            "sqlite" | "sqlite3" => Some(StorageKind::Sqlite),
            _ => None,
        }
    }

    /// The values `--help` lists.
    pub const VALUES: &'static str = "jsonl, sqlite";
}

impl fmt::Display for StorageKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Parse `--storage`, or report the valid set the way upstream's argument
/// parser does (`Error: Invalid storage "x". Valid values: jsonl, sqlite`).
pub fn parse_storage(raw: &str) -> Result<StorageKind, String> {
    StorageKind::parse(raw).ok_or_else(|| {
        format!(
            "Invalid storage \"{raw}\". Valid values: {}",
            StorageKind::VALUES
        )
    })
}

/// The upstream session-file version this port writes
/// (`CURRENT_SESSION_VERSION` in `session-manager.ts`).
pub const SESSION_VERSION: u32 = 3;

/// The file extension each backend uses.
pub fn extension_for(kind: StorageKind) -> &'static str {
    match kind {
        StorageKind::Jsonl => "jsonl",
        StorageKind::Sqlite => "sqlite",
    }
}

/// True when `path` is a session file of either backend.
pub fn is_session_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("jsonl") | Some("sqlite")
    )
}

/// Which backend a file belongs to, by extension.
pub fn kind_of(path: &Path) -> Option<StorageKind> {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("jsonl") => Some(StorageKind::Jsonl),
        Some("sqlite") => Some(StorageKind::Sqlite),
        _ => None,
    }
}

/// Name a new session file the way upstream does
/// (`session-manager.ts:949`): `<ISO with ':' and '.' replaced by '-'>_<id>.jsonl`.
///
/// The timestamp prefix is what makes "most recent session" a lexicographic
/// sort of the file names, which is how `--continue` picks without opening
/// every candidate.
///
/// The id is sanitised here, at the one place every backend's file name is
/// built, because an id does not always come from `new_session_id`: `--session
/// <arg>` takes whatever the user typed, and `commands::session` mints
/// time-based ones. Both are already file-safe and pass through unchanged, so
/// this only bites the case that would otherwise let a `--session ../../x`
/// write outside the session directory.
pub fn session_file_name(kind: StorageKind, timestamp: &str, session_id: &str) -> String {
    let stamp = timestamp.replace([':', '.'], "-");
    format!(
        "{stamp}_{}.{}",
        pi_session::export::sanitise(session_id),
        extension_for(kind)
    )
}

/// A random session id in upstream's shape (`createSessionId` →
/// `crypto.randomUUID`, a lowercase hyphenated UUID).
pub fn new_session_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// The current time as an RFC-3339 / ISO-8601 string with a `Z` suffix,
/// matching JavaScript's `new Date().toISOString()` — which is the
/// spelling every upstream session timestamp uses.
pub fn iso_timestamp_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Upstream's `SessionHeader`, the first line of every JSONL session file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionHeader {
    /// Always `"session"`; the discriminator upstream switches on.
    #[serde(rename = "type", default = "session_header_type")]
    pub kind: String,
    /// Session format version. v1 files omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    /// Session identifier.
    pub id: String,
    /// ISO-8601 creation time.
    pub timestamp: String,
    /// Working directory the session started in.
    #[serde(default)]
    pub cwd: String,
    /// Path of the session this one was forked from, when it was.
    ///
    /// camelCase on the wire: upstream's `SessionHeader.parentSession`
    /// (`session-manager.ts:38`), which is where a resumed branch reads
    /// where it came from. A `parent_session` line would be a field
    /// upstream never looks for, so the branch would look like it started
    /// from nothing.
    #[serde(
        rename = "parentSession",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub parent_session: Option<String>,
}

/// The literal `type` of a header line.
fn session_header_type() -> String {
    "session".to_string()
}

impl SessionHeader {
    /// Build a header for a session created now.
    pub fn new(id: String, cwd: &Path) -> Self {
        Self {
            kind: "session".to_string(),
            version: Some(SESSION_VERSION),
            id,
            timestamp: iso_timestamp_now(),
            cwd: cwd.to_string_lossy().into_owned(),
            parent_session: None,
        }
    }

    /// Creation time as milliseconds since the unix epoch, for the
    /// `SessionRef` ordering the picker uses. Unparseable timestamps sort
    /// as `0` rather than failing the listing.
    pub fn created_at_millis(&self) -> i64 {
        chrono::DateTime::parse_from_rfc3339(&self.timestamp)
            .map(|parsed| parsed.timestamp_millis())
            .unwrap_or(0)
    }
}

/// A session as the listing commands and the picker see it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionSummary {
    /// Path to the file holding the session.
    pub path: PathBuf,
    /// Session identifier.
    pub id: String,
    /// Creation time in milliseconds since the unix epoch.
    pub created_at: i64,
    /// Version string of the pi build that wrote it, when recorded.
    pub version: Option<String>,
    /// Working directory recorded in the header.
    pub cwd: Option<String>,
    /// Number of entries (header excluded).
    pub entry_count: i64,
    /// Display name set with `--name` / `/name`.
    pub name: Option<String>,
    /// Which backend holds it.
    pub kind: StorageKind,
}

impl SessionSummary {
    /// Sort key for "newest first".
    pub fn sort_key(&self) -> (i64, &str) {
        (self.created_at, self.id.as_str())
    }
}

/// Every session under `root`, from both backends, newest first.
///
/// Upstream scopes sessions per working directory
/// (`sessions/--<encoded-cwd>--/…`), so the root's own files and its
/// immediate subdirectories are both scanned. Deeper nesting is not a thing
/// the layout produces, so it is not walked: a listing that silently
/// recursed would surface sessions the CLI itself can never resume.
///
/// An unreadable or non-session file is skipped rather than failing the
/// listing — one corrupt transcript must not hide every real session.
pub fn list_all(root: &Path) -> Vec<SessionSummary> {
    let mut out = jsonl::list_sessions(root).unwrap_or_default();
    out.extend(sqlite::list_sessions(root).unwrap_or_default());
    let Ok(children) = std::fs::read_dir(root) else {
        out.sort_by(|left, right| right.sort_key().cmp(&left.sort_key()));
        return out;
    };
    for child in children.flatten() {
        let path = child.path();
        if !path.is_dir() {
            continue;
        }
        out.extend(jsonl::list_sessions(&path).unwrap_or_default());
        out.extend(sqlite::list_sessions(&path).unwrap_or_default());
    }
    out.sort_by(|left, right| right.sort_key().cmp(&left.sort_key()));
    out
}

/// The session file holding `session_id` under `root`, from either backend.
pub fn find_all(root: &Path, session_id: &str) -> Option<SessionSummary> {
    list_all(root)
        .into_iter()
        .find(|summary| summary.id == session_id)
}

/// Read the entries of the session stored in `path`.
///
/// `path` may be either backend; the extension decides which reader runs.
/// `None` means "this file is not a session of the given id" rather than a
/// hard error, because a listing can legitimately hold several sessions.
pub fn entries_for(path: &Path, session_id: &str) -> Option<Vec<SessionEntry>> {
    match kind_of(path)? {
        StorageKind::Jsonl => {
            let (header, wire, _) = jsonl::read_lines(path).ok()?;
            if header.as_ref()?.id != session_id {
                return None;
            }
            Some(jsonl::to_protocol_entries(&wire))
        }
        StorageKind::Sqlite => sqlite::entries(path, session_id).ok(),
    }
}

/// Create a new session file under `root` and return its path.
///
/// The header is written immediately, so the file is discoverable by
/// `--continue` (and by upstream) from the moment it exists. Callers that
/// keep appending use [`append_entry`].
pub fn start_session(
    root: &Path,
    kind: StorageKind,
    header: &SessionHeader,
) -> Result<PathBuf, String> {
    let path = root.join(session_file_name(kind, &header.timestamp, &header.id));
    match kind {
        StorageKind::Jsonl => {
            jsonl::JsonlWriter::create(&path, header).map_err(|err| err.to_string())?;
        }
        StorageKind::Sqlite => {
            sqlite::create(&path, header).map_err(|err| err.to_string())?;
        }
    }
    Ok(path)
}

/// Append one entry to an existing session file.
///
/// `path` is the file to append to. `None` means "the caller has no open
/// session yet"; the entry is then dropped rather than written somewhere
/// unpredictable, and the `Ok("")` result says so.
pub fn append_entry(
    root: &Path,
    kind: StorageKind,
    path: Option<&Path>,
    entry: &SessionEntry,
) -> Result<PathBuf, String> {
    let Some(path) = path else {
        return Ok(PathBuf::new());
    };
    match kind {
        StorageKind::Jsonl => {
            // `JsonlWriter::create` is append-mode: it re-reads the tail to
            // keep the parent chain going across processes, which is what
            // makes an entry appended by a later RPC call land on the same
            // chain instead of forking a new root.
            // A headerless file still needs one before anything can be
            // appended; the cwd is unknowable here, so the process's own
            // working directory is the honest guess.
            let header = jsonl::read_lines(path)
                .map_err(|err| err.to_string())?
                .0
                .unwrap_or_else(|| {
                    SessionHeader::new(
                        String::new(),
                        &std::env::current_dir().unwrap_or_else(|_| root.to_path_buf()),
                    )
                });
            let mut writer =
                jsonl::JsonlWriter::create(path, &header).map_err(|err| err.to_string())?;
            writer.append(entry).map_err(|err| err.to_string())?;
        }
        StorageKind::Sqlite => {
            sqlite::append(path, entry).map_err(|err| err.to_string())?;
        }
    }
    Ok(path.to_path_buf())
}

/// Open a session file the way `switch_session` needs it: header plus the
/// entries already on disk.
///
/// `Ok(None)` means "not a session file" (wrong extension, no header) so a
/// caller can report the path it was handed instead of a parse error for a
/// file that was never a session.
pub fn read_session(path: &Path) -> Result<Option<(SessionHeader, Vec<SessionEntry>)>, String> {
    let Some(kind) = kind_of(path) else {
        return Ok(None);
    };
    match kind {
        StorageKind::Jsonl => {
            // Older-version files are upgraded and written back on open,
            // like upstream's `_loadEntries`. A read-only file still loads
            // (the in-memory migration in `read_lines` applies either way).
            let _ = jsonl::migrate_in_place(path);
            let (header, wire, _) = jsonl::read_lines(path).map_err(|err| err.to_string())?;
            let Some(header) = header else {
                return Ok(None);
            };
            Ok(Some((header, jsonl::to_protocol_entries(&wire))))
        }
        StorageKind::Sqlite => {
            let summary = sqlite::summarize(path).map_err(|err| err.to_string())?;
            let entries = sqlite::entries(path, &summary.id).map_err(|err| err.to_string())?;
            let header = SessionHeader {
                id: summary.id,
                timestamp: chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
                    summary.created_at,
                )
                .unwrap_or_else(chrono::Utc::now)
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                cwd: summary.cwd.unwrap_or_default(),
                version: Some(SESSION_VERSION),
                kind: "session".to_string(),
                parent_session: None,
            };
            Ok(Some((header, entries)))
        }
    }
}

/// The entry recording a model switch, upstream's `ModelChangeEntry`
/// (`session-manager.ts`). Append it when the user switches model so the
/// other build resumes in the same one.
pub fn model_change_entry(provider: &str, model_id: &str) -> SessionEntry {
    SessionEntry::Extension {
        extension: "model_change".to_string(),
        kind: "model_change".to_string(),
        payload: serde_json::json!({ "provider": provider, "modelId": model_id }),
    }
}

/// The entry recording a thinking-level change, upstream's
/// `ThinkingLevelChangeEntry`.
pub fn thinking_level_change_entry(level: &str) -> SessionEntry {
    SessionEntry::Extension {
        extension: "thinking_level_change".to_string(),
        kind: "thinking_level_change".to_string(),
        payload: serde_json::json!({ "thinkingLevel": level }),
    }
}

/// The model and thinking level a JSONL session was left in, for a resume to
/// restore (upstream's `buildSessionContext().model` / `.thinkingLevel`).
///
/// `None` for a SQLite session or an unreadable file: only the JSONL layout
/// carries `model_change` / `thinking_level_change` entries in upstream's
/// shape.
pub fn read_session_settings(path: &Path) -> Option<jsonl::SessionSettings> {
    if kind_of(path)? != StorageKind::Jsonl {
        return None;
    }
    let (_, wire, _) = jsonl::read_lines(path).ok()?;
    Some(jsonl::session_settings(&wire))
}

/// Create a session file at an exact `path`, whichever backend.
///
/// [`start_session`] names the file itself; this variant takes the name,
/// because the interactive driver and `switch_session` already know which
/// file they mean and must not end up with a different one than the path
/// they hand out.
pub fn create_session(
    path: &Path,
    kind: StorageKind,
    header: &SessionHeader,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
    }
    match kind {
        StorageKind::Jsonl => jsonl::JsonlWriter::create(path, header)
            .map(|_| ())
            .map_err(|err| err.to_string()),
        StorageKind::Sqlite => sqlite::create(path, header).map_err(|err| err.to_string()),
    }
}

/// Read a session file into the same decoded-entry view a `SessionReader`
/// produces, whichever backend holds it.
///
/// This is the read seam `/tree`, `/fork` and the pickers go through, so
/// that "an entry with this id and this parent" means the same thing on both
/// backends. `name` is filled for SQLite out of `sessions.metadata` and for
/// JSONL out of the trailing `session_info` entry — the two places the two
/// writers put it.
pub fn load_store(path: &Path) -> Result<pi_session::SessionStore, String> {
    let Some(kind) = kind_of(path) else {
        return Err(format!(
            "{} is not a session file (expected .jsonl or .sqlite)",
            path.display()
        ));
    };
    match kind {
        StorageKind::Sqlite => {
            let summary = sqlite::summarize(path).map_err(|err| err.to_string())?;
            let reader = pi_session::SessionReader::open(path).map_err(|err| err.to_string())?;
            let entries = reader
                .iter_entries(&summary.id)
                .map_err(|err| err.to_string())?;
            Ok(pi_session::SessionStore {
                entries,
                name: reader.session_name(&summary.id).ok().flatten(),
            })
        }
        StorageKind::Jsonl => {
            let (_, wire, _) = jsonl::read_lines(path).map_err(|err| err.to_string())?;
            let entries = jsonl::to_decoded_entries(&wire);
            let name = crate::session_store::session_name(path, "");
            Ok(pi_session::SessionStore { entries, name })
        }
    }
}

/// Every entry of the session in `path` as upstream's `SessionEntry` objects
/// (header excluded), with the ids the file holds: what `SessionManager
/// .getEntries()` returns, and what `fork` / `get_entries since` accept.
///
/// JSONL entries are the file's own lines. A SQLite row has no upstream
/// line, so its entry is flattened with the row's id, parent and time.
pub fn wire_entries(path: &Path) -> Result<Vec<serde_json::Value>, String> {
    let Some(kind) = kind_of(path) else {
        return Err(format!(
            "{} is not a session file (expected .jsonl or .sqlite)",
            path.display()
        ));
    };
    match kind {
        StorageKind::Jsonl => {
            let (_, wire, _) = jsonl::read_lines(path).map_err(|err| err.to_string())?;
            Ok(wire
                .iter()
                .filter(|entry| entry.kind != "session" && entry.id.is_some())
                .filter_map(|entry| serde_json::to_value(entry).ok())
                .collect())
        }
        StorageKind::Sqlite => {
            let store = load_store(path)?;
            Ok(store
                .entries
                .iter()
                .filter_map(|row| {
                    let id = row.entry_id.clone()?;
                    let mut wire =
                        jsonl::wire_entry_with_id(&row.entry, row.parent_entry_id.clone(), id);
                    wire.timestamp = chrono::DateTime::from_timestamp_millis(row.timestamp)
                        .map(|stamp| stamp.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
                    serde_json::to_value(wire).ok()
                })
                .collect())
        }
    }
}

/// The id of the session stored in `path`, whichever backend holds it.
///
/// `None` when the file does not exist or holds no session — a caller that
/// has a *path* rather than an id (`ctx.switchSession`) needs exactly that
/// distinction, and it is the same one [`read_session`] draws.
pub fn latest_session_id(path: &Path) -> Result<Option<String>, String> {
    Ok(read_session(path)?.map(|(header, _)| header.id))
}

/// Move the session's leaf pointer onto `entry_id`.
///
/// The next append attaches under that entry instead of the current tail —
/// upstream's `SessionManager.branch` (`session-manager.ts:1373`). Nothing
/// is rewritten: the entries keep their positions and only the pointer that
/// decides where the *next* one goes moves, which is what makes `/tree` a
/// navigation rather than a destructive edit.
///
/// SQLite keeps the pointer in `sessions.next_seq`'s sibling column
/// (`SessionWriter::set_leaf`); JSONL keeps it in the writer's own cursor,
/// so the file is reopened, re-pointed and closed — the pointer is not part
/// of the format, it is part of the process that is appending.
pub fn set_leaf(path: &Path, session_id: &str, entry_id: &str) -> Result<(), String> {
    let Some(kind) = kind_of(path) else {
        return Err(format!(
            "{} is not a session file (expected .jsonl or .sqlite)",
            path.display()
        ));
    };
    match kind {
        StorageKind::Sqlite => {
            let writer = pi_session::SessionWriter::open(path).map_err(|err| err.to_string())?;
            writer.resume(session_id).map_err(|err| err.to_string())?;
            writer
                .set_leaf(session_id, entry_id)
                .map_err(|err| err.to_string())?;
            writer.checkpoint().map_err(|err| err.to_string())?;
            Ok(())
        }
        StorageKind::Jsonl => {
            let header = match read_session(path)? {
                Some((header, _)) => header,
                None => {
                    return Err(format!(
                        "{} is not a session file (no session header)",
                        path.display()
                    ))
                }
            };
            let mut writer =
                jsonl::JsonlWriter::create(path, &header).map_err(|err| err.to_string())?;
            writer.set_leaf(Some(entry_id.to_string()));
            Ok(())
        }
    }
}

/// The session's display name, whichever backend holds it.
///
/// The two backends store it in different places — SQLite in
/// `sessions.metadata`, upstream as a `session_info` entry — and that is
/// exactly why this is one function: a `/resume` that read only one of them
/// would show a name for one backend and "unnamed" for the other, with
/// nothing on screen to explain the difference.
pub fn session_name(path: &Path, session_id: &str) -> Option<String> {
    match kind_of(path) {
        Some(StorageKind::Sqlite) => pi_session::SessionReader::open(path)
            .ok()
            .and_then(|reader| reader.session_name(session_id).ok().flatten()),
        Some(StorageKind::Jsonl) => {
            // The whole file, not the active branch: a name set on a branch
            // the user later left is still the session's name
            // (`getSessionName`).
            let (_, wire, _) = jsonl::read_lines(path).ok()?;
            jsonl::session_name_from_wire(&wire)
        }
        None => {
            let (_, entries) = read_session(path).ok().flatten()?;
            entries.iter().rev().find_map(|entry| match entry {
                SessionEntry::Extension {
                    extension,
                    kind,
                    payload,
                    ..
                } if extension == "session" && kind == "session_name" => payload
                    .get("name")
                    .and_then(|value| value.as_str())
                    .map(str::to_string),
                _ => None,
            })
        }
    }
}

/// Set the session's display name, whichever backend holds it.
///
/// The two backends store a name very differently — SQLite has a
/// `sessions.metadata` column, upstream has a `session_info` *entry* — and
/// that difference is the whole reason this is a function here rather than
/// an open-coded branch at each call site: a `/name` that wrote only one of
/// them would show up in `pi session list` and vanish from `--continue`.
pub fn set_session_name(path: &Path, session_id: &str, name: &str) -> Result<(), String> {
    let Some(kind) = kind_of(path) else {
        return Err(format!(
            "{} is not a session file (expected .jsonl or .sqlite)",
            path.display()
        ));
    };
    match kind {
        StorageKind::Jsonl => {
            let header = match read_session(path)? {
                Some((header, _)) => header,
                None => SessionHeader::new(
                    session_id.to_string(),
                    &std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
                ),
            };
            let mut writer =
                jsonl::JsonlWriter::create(path, &header).map_err(|err| err.to_string())?;
            // Upstream models a name as an entry (`appendSessionInfo`,
            // `session-manager.ts:1151`), so a reader that replays the file
            // finds it in the same place the TypeScript build would.
            writer
                .append(&SessionEntry::Extension {
                    extension: "session".to_string(),
                    kind: "session_name".to_string(),
                    payload: serde_json::json!({ "name": name }),
                })
                .map(|_| ())
                .map_err(|err| err.to_string())
        }
        StorageKind::Sqlite => {
            let writer = pi_session::SessionWriter::open(path).map_err(|err| err.to_string())?;
            writer.resume(session_id).map_err(|err| err.to_string())?;
            writer
                .set_session_name(name)
                .map_err(|err| err.to_string())?;
            writer.checkpoint().map_err(|err| err.to_string())?;
            Ok(())
        }
    }
}

/// One message as the store's own entry type.
///
/// The RPC `get_entries` / `get_tree` verbs answer with upstream wire
/// entries, and the shared message log they project from is flat, so the
/// two need a mapping. It lives here — next to [`entries_for`], which
/// produces the same entries from a file — so the two projections cannot
/// drift: one converts a file, this one converts a live message.
pub fn entry_from_message(message: &pi_protocol::Message) -> pi_protocol::SessionEntry {
    use pi_protocol::{Message, Role, SessionEntry};
    match message.role {
        Role::User => SessionEntry::UserMessage(Message {
            role: Role::User,
            content: message.content.clone(),
            model: None,
        }),
        Role::Assistant => SessionEntry::AssistantMessage(pi_protocol::AssistantMessage {
            model: message.model.clone().unwrap_or_default(),
            content: message.content.clone(),
            stop_reason: pi_protocol::StopReason::Stop,
            usage: pi_protocol::Usage::default(),
            error_message: None,
        }),
        Role::Tool => {
            let result = message.content.iter().find_map(|block| match block {
                pi_protocol::Content::ToolResult(result) => Some(result.clone()),
                _ => None,
            });
            match result {
                Some(result) => SessionEntry::ToolResult(result),
                // A tool-role message with no result block is not something
                // the loop produces; keep it addressable rather than
                // silently dropping it from `get_entries`.
                None => SessionEntry::UserMessage(Message {
                    role: Role::User,
                    content: message.content.clone(),
                    model: None,
                }),
            }
        }
        Role::System => SessionEntry::Extension {
            extension: "system".to_string(),
            kind: "message".to_string(),
            payload: serde_json::json!({ "content": message.content }),
        },
    }
}

/// Rebuild the agent's message log from stored entries.
///
/// The interactive session lifecycle has the same function for the TUI's
/// attach path; this one is public so the RPC `switch_session` verb can
/// reuse the identical reconstruction instead of a second, subtly
/// different one.
pub fn entries_to_messages(entries: &[SessionEntry]) -> Vec<pi_protocol::Message> {
    use pi_protocol::{Content, Message, Role, SessionEntry};
    let mut messages = Vec::new();
    for entry in entries {
        match entry {
            SessionEntry::UserMessage(message) => messages.push(message.clone()),
            SessionEntry::AssistantMessage(message) => messages.push(Message {
                role: Role::Assistant,
                content: message.content.clone(),
                model: Some(message.model.clone()).filter(|model| !model.is_empty()),
            }),
            SessionEntry::ToolCall(call) => messages.push(Message {
                role: Role::Assistant,
                content: vec![Content::ToolCall(call.clone())],
                model: None,
            }),
            SessionEntry::ToolResult(result) => messages.push(Message {
                role: Role::Tool,
                content: vec![Content::ToolResult(result.clone())],
                model: None,
            }),
            SessionEntry::Compaction {
                summary,
                retained_tail,
                ..
            } => {
                messages.clear();
                messages.push(Message {
                    role: Role::System,
                    content: vec![Content::text(summary.clone())],
                    model: None,
                });
                messages.extend(retained_tail.iter().cloned());
            }
            SessionEntry::Extension {
                extension, payload, ..
            } if extension == "custom_message" => {
                // An extension-injected message participates in context
                // as a user message (upstream `buildSessionContext`).
                let text = match payload.get("content") {
                    Some(serde_json::Value::String(text)) => text.clone(),
                    Some(serde_json::Value::Array(blocks)) => blocks
                        .iter()
                        .filter_map(|block| block.get("text").and_then(|t| t.as_str()))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => String::new(),
                };
                if !text.is_empty() {
                    messages.push(Message {
                        role: Role::User,
                        content: vec![Content::text(text)],
                        model: None,
                    });
                }
            }
            SessionEntry::Extension { .. } => {
                if let Some(bash) = pi_protocol::BashExecutionMessage::from_entry(entry) {
                    messages.extend(bash.context_message());
                } else if let Some(summary) =
                    crate::compaction::branch_summary::entry_summary(entry)
                {
                    messages.push(crate::compaction::branch_summary::branch_summary_message(
                        summary,
                    ));
                }
            }
            SessionEntry::Header { .. } => {}
        }
    }
    messages
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsonl_is_the_default_backend() {
        assert_eq!(StorageKind::default(), StorageKind::Jsonl);
        assert_eq!(parse_storage("jsonl").unwrap(), StorageKind::Jsonl);
        assert_eq!(parse_storage("SQLite").unwrap(), StorageKind::Sqlite);
        assert_eq!(parse_storage(" sqlite3 ").unwrap(), StorageKind::Sqlite);
    }

    #[test]
    fn an_unknown_backend_is_reported_like_upstream_reports_a_bad_flag() {
        let err = parse_storage("mysql").unwrap_err();
        assert_eq!(
            err,
            "Invalid storage \"mysql\". Valid values: jsonl, sqlite"
        );
    }

    #[test]
    fn session_file_names_sort_newest_first() {
        let early = session_file_name(
            StorageKind::Jsonl,
            "2026-10-13T07:55:12.345Z",
            "aaaaaaaa-1111-4111-8111-111111111111",
        );
        let late = session_file_name(
            StorageKind::Jsonl,
            "2026-10-13T08:55:12.345Z",
            "bbbbbbbb-2222-4222-8222-222222222222",
        );
        assert_eq!(
            early,
            "2026-10-13T07-55-12-345Z_aaaaaaaa-1111-4111-8111-111111111111.jsonl"
        );
        assert!(early < late, "the timestamp prefix must sort the names");
    }

    #[test]
    fn session_ids_are_uuid_v4_shaped_and_unique() {
        let first = new_session_id();
        let second = new_session_id();
        assert_eq!(first.len(), 36, "{first}");
        assert_eq!(first, first.to_ascii_lowercase());
        assert_eq!(first.as_bytes()[14], b'4', "version nibble: {first}");
        assert!(
            matches!(first.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
            "variant nibble: {first}"
        );
        assert_ne!(first, second, "two sessions must not collide");
    }

    #[test]
    fn both_backends_are_recognised_by_extension() {
        assert_eq!(kind_of(Path::new("a.jsonl")), Some(StorageKind::Jsonl));
        assert_eq!(kind_of(Path::new("a.sqlite")), Some(StorageKind::Sqlite));
        assert_eq!(kind_of(Path::new("a.txt")), None);
        assert!(is_session_file(Path::new("a.jsonl")));
        assert!(is_session_file(Path::new("a.sqlite")));
        assert!(!is_session_file(Path::new("a.txt")));
    }

    #[test]
    fn listing_a_tree_finds_both_backends_and_skips_junk() {
        let root = std::env::temp_dir().join(format!("pi-store-list-{}", uuid::Uuid::new_v4()));
        let project = root.join("--tmp-demo--");
        std::fs::create_dir_all(&project).expect("create project dir");

        let header = |id: &str, timestamp: &str| {
            serde_json::json!({
                "type": "session", "version": SESSION_VERSION,
                "id": id, "timestamp": timestamp, "cwd": "/tmp/demo",
            })
        };
        let older =
            project.join("2026-10-13T07-55-12-345Z_aaaaaaaa-1111-4111-8111-111111111111.jsonl");
        let newer =
            project.join("2026-10-13T08-55-12-345Z_bbbbbbbb-2222-4222-8222-222222222222.jsonl");
        std::fs::write(
            &older,
            format!("{}\n", header("old", "2026-10-13T07:55:12.345Z")),
        )
        .expect("write older");
        std::fs::write(
            &newer,
            format!("{}\n", header("new", "2026-10-13T08:55:12.345Z")),
        )
        .expect("write newer");
        std::fs::write(project.join("notes.txt"), "not a session").expect("write stray");

        let writer = pi_session::SessionWriter::open(project.join("legacy.sqlite"))
            .expect("open sqlite session");
        writer
            .write_header(SessionEntry::Header {
                id: "mid".into(),
                created_at: chrono::DateTime::parse_from_rfc3339("2026-10-13T08:00:00.000Z")
                    .expect("fixed stamp")
                    .with_timezone(&chrono::Utc),
                version: "0.1.0".into(),
            })
            .expect("create sqlite session");

        let listed = list_all(&root);
        let ids: Vec<&str> = listed.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["new", "mid", "old"],
            "newest first, both backends"
        );
        assert_eq!(listed[0].kind, StorageKind::Jsonl);
        assert_eq!(listed[1].kind, StorageKind::Sqlite);

        assert_eq!(
            find_all(&root, "mid").map(|s| s.kind),
            Some(StorageKind::Sqlite)
        );
        assert!(find_all(&root, "missing").is_none());

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn entries_are_read_through_whichever_backend_holds_them() {
        let root = std::env::temp_dir().join(format!("pi-store-entries-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).expect("create root");

        let jsonl_path = root.join("s.jsonl");
        std::fs::write(
            &jsonl_path,
            concat!(
                r#"{"type":"session","version":3,"id":"abc","timestamp":"2026-10-13T07:55:12.345Z","cwd":"/tmp/x"}"#,
                "\n",
                r#"{"type":"message","id":"1","parentId":null,"timestamp":"2026-10-13T07:55:13.000Z","message":{"role":"user","content":"hi"}}"#,
                "\n",
            ),
        )
        .expect("write jsonl");
        let entries = entries_for(&jsonl_path, "abc").expect("entries by id");
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert!(matches!(entries[0], SessionEntry::UserMessage { .. }));
        assert!(
            entries_for(&jsonl_path, "other").is_none(),
            "a wrong id must not read another session's entries"
        );

        let db = root.join("s.sqlite");
        let writer = pi_session::SessionWriter::open(&db).expect("open sqlite");
        writer
            .write_header(SessionEntry::Header {
                id: "sqlite-id".into(),
                created_at: chrono::Utc::now(),
                version: "0.1.0".into(),
            })
            .expect("create");
        assert_eq!(
            entries_for(&db, "sqlite-id").expect("sqlite entries").len(),
            0
        );
        assert!(entries_for(&root.join("notes.txt"), "abc").is_none());

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_header_carries_the_version_cwd_and_creation_time() {
        let header = SessionHeader::new("abc".into(), Path::new("/tmp/x"));
        assert_eq!(header.kind, "session");
        assert_eq!(header.version, Some(SESSION_VERSION));
        assert_eq!(header.cwd, "/tmp/x");
        assert!(header.created_at_millis() > 0, "{header:?}");
    }
}
