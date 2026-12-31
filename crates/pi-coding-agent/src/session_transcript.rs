//! The interactive session's entry mirror.
//!
//! What this file is for
//! ---------------------
//!
//! An interactive session used to write **nothing** to its database beyond
//! the header, the session name and label changes. The transcript lived
//! only in the TUI's message view, which is a `Vec<MessageItem>` with no
//! ids and no parent links — so on quit the conversation was gone, `/resume`
//! restored an empty session, `/tree` had nothing to navigate, and
//! `ctx.sessionManager`'s eight entry-tree methods had no data to answer
//! from and raised `ERR_PI_SDK_UNIMPLEMENTED`.
//!
//! [`TranscriptStore`] is the fix and the reason it is one type rather
//! than three: the writer, the in-memory list, and the derived views are
//! three views of one thing, and splitting them is how they drift. The list
//! is updated in the same call that stages the row, and every derived view
//! is computed from the list.
//!
//! Why the events, not the agent's state
//! ------------------------------------
//!
//! The obvious source is "whatever the agent currently holds", and it is
//! the wrong one. `pi_protocol::Message` is `{ role, content, model }` —
//! it has no `stopReason` and no `usage`, so re-deriving an
//! `AssistantMessage` from it writes a transcript claiming every turn
//! stopped for `stop` reason at zero tokens. `AgentEvent::MessageEnd`
//! carries the assembled `AssistantMessage` with both fields intact, which
//! is why the store plugs in as an [`AgentEventHandler`] rather than
//! polling. `print_mode.rs` writes its transcript from the same place.
//!
//! What is deliberately not written
//! --------------------------------
//!
//! Tool calls and tool results. Upstream keeps them inside the assistant
//! message's `content` array, and this store writes the assistant message
//! whole — so they are already in the file, and a separate `tool_call`
//! row would duplicate them. `print_mode.rs` has established the same
//! contract: "tool calls, tool results, and extension entries are
//! skipped".
//!
//! Failure policy
//! --------------
//!
//! A session write never fails a turn. Every entry point logs and returns,
//! exactly as `print_mode`'s `SessionHandle::append_assistant` does. A
//! read-only or full disk degrades the transcript, and degrading the
//! transcript is strictly better than losing the user's turn.

use parking_lot::Mutex;
use pi_extensions::session_state::{TranscriptEntry, TranscriptNode};
use pi_protocol::{AssistantMessage, Message, SessionEntry, ToolResult};
use pi_session::{
    build_tree, row_body, SessionReader, SessionTreeNode, SessionWriter, StagedEntry,
};
use pi_tui::app::AgentEventHandler;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::session_store::jsonl::{self, JsonlWriter, WireEntry};
use crate::session_store::{self, SessionHeader, StorageKind};

/// Where a [`TranscriptStore`]'s entries are durably kept.
///
/// The mirror, the projections and every derived view are backend-agnostic:
/// they are computed from the in-memory `entries` list, so switching the
/// backend changes only where a row is written and re-read, never what a
/// reader of `ctx.sessionManager` sees. That is the point of the enum — a
/// second, JSONL-shaped projection would be a second thing to keep correct.
pub enum TranscriptBackend {
    /// The upstream-v4 SQLite database (`--storage sqlite`).
    Sqlite {
        /// The file the rows are staged into.
        path: PathBuf,
        /// The staging writer, flushed by [`TranscriptStore::commit`].
        writer: SessionWriter,
    },
    /// Upstream's own JSONL session file, the default.
    ///
    /// `path` is carried alongside the writer because a reload has to
    /// re-read the file, and `JsonlWriter` deliberately exposes no way to
    /// re-read what it wrote: it is an append cursor, not a reader.
    Jsonl {
        /// The file being appended to.
        path: PathBuf,
        /// The append cursor, holding the parent chain and the file handle.
        writer: JsonlWriter,
    },
}

impl TranscriptBackend {
    /// The file the transcript lives in.
    fn path(&self) -> &Path {
        match self {
            Self::Sqlite { path, .. } | Self::Jsonl { path, .. } => path,
        }
    }
}

/// The live mirror of one interactive session's entry tree.
pub struct TranscriptStore {
    backend: TranscriptBackend,
    session_id: String,
    /// Every entry except the header, in append order. The index into
    /// this is what `by_id` resolves to.
    entries: Vec<StagedEntry>,
    /// Entry id → index into [`Self::entries`].
    by_id: HashMap<String, usize>,
    /// The session header entry, which upstream keeps in `fileEntries`
    /// with `type === "session"` and filters out of `getEntries()`.
    header: Option<StagedEntry>,
    /// Latest label per target entry id.
    labels: HashMap<String, (String, i64)>,
    /// The session's active leaf — upstream's `leafId`.
    ///
    /// Not simply "the last entry": `/tree` moves the pointer backwards so
    /// the next append branches, and upstream's `getLeafId()` reports the
    /// moved pointer (`session-manager.ts:1209`). Deriving it from the tail
    /// would tell an extension the leaf is where it just navigated away
    /// from.
    leaf: Option<String>,
    /// A version of everything the projection reads. Bumped on every
    /// mutation so the driver's per-frame projection can be cached on it
    /// instead of rebuilt twenty times a second.
    revision: u64,
    /// Why the last write to the session file failed, if it did.
    ///
    /// Sticky, and only cleared by a write that lands. A transcript that has
    /// stopped accepting writes is a different situation from one that had a
    /// hiccup: the turn still completes and the model still has the history in
    /// context, so the file on disk quietly stops matching what the session
    /// thinks it said. That gap is invisible until a later `/resume` or
    /// `/fork` replays a transcript with holes in it. A caller can read this
    /// and tell the user instead of leaving a `tracing` line to scroll past.
    write_error: Option<String>,
    /// The last `(provider, model id)` recorded with
    /// [`Self::append_model_change`] or found on reload, so a repeat is not
    /// written twice.
    current_model: Option<(String, String)>,
    /// The last thinking level recorded or found on reload.
    current_thinking_level: Option<String>,
}

impl TranscriptStore {
    /// Open (or create) the session database at `path` and attach to
    /// `session_id`, loading whatever is already stored.
    ///
    /// Reloading is not optional. A session resumed with `--continue` has
    /// its entries on disk and none in memory, and a mirror that started
    /// empty would report `getEntries() === []` for a session with a
    /// thousand messages in it — the same lie the gap error was avoiding,
    /// only quieter.
    pub fn open(path: impl AsRef<Path>, session_id: &str) -> pi_session::Result<Self> {
        let path = path.as_ref();
        // The file names its own backend. Callers that already know it —
        // the driver, which parsed `--storage` — should say so with
        // `open_with_kind`, because a `/new` picks the file name from the
        // same value and the two must not disagree.
        let kind = session_store::kind_of(path).unwrap_or(StorageKind::Sqlite);
        Self::open_with_kind(path, session_id, kind)
    }

    /// Open (or create) the session transcript at `path` using `kind`.
    ///
    /// The backend is an input rather than a property of `path` because a
    /// session file that does not exist yet has no extension to sniff, and
    /// `/new` under `--storage jsonl` must produce a `.jsonl` file rather
    /// than falling back to the SQLite shape.
    pub fn open_with_kind(
        path: impl AsRef<Path>,
        session_id: &str,
        kind: StorageKind,
    ) -> pi_session::Result<Self> {
        let path = path.as_ref();
        let backend = match kind {
            StorageKind::Sqlite => {
                let writer = SessionWriter::open(path)?;
                // `resume` is the right call for a session that already
                // exists and the wrong one for a brand-new one: it needs the
                // `sessions` row to continue the sequence from. A `/new`
                // hands the loop a path with no row yet, so the header is
                // stamped here rather than making every caller remember to do
                // it first — and doing it twice is harmless, because
                // `write_header` leaves an existing row alone.
                if writer.resume(session_id).is_err() {
                    writer.write_header(SessionEntry::Header {
                        id: session_id.to_string(),
                        created_at: chrono::Utc::now(),
                        version: env!("CARGO_PKG_VERSION").to_string(),
                    })?;
                    writer.resume(session_id)?;
                }
                TranscriptBackend::Sqlite {
                    path: path.to_path_buf(),
                    writer,
                }
            }
            StorageKind::Jsonl => {
                // The header line is upstream's, and it has to be there
                // before the first append: `--continue` and the TypeScript
                // build both discover a session by it. Reopening an existing
                // file leaves the one it has alone (`JsonlWriter::create`
                // only writes a header when there is none).
                let header = match session_store::read_session(path) {
                    Ok(Some((header, _))) => header,
                    // No header, or no file: either way this process is
                    // about to be the first writer, and the header it
                    // stamps is the one every later reader will see.
                    _ => Self::fresh_header(session_id),
                };
                let writer = JsonlWriter::create(path, &header)
                    .map_err(|err| pi_session::SessionError::Other(err.to_string()))?;
                TranscriptBackend::Jsonl {
                    path: path.to_path_buf(),
                    writer,
                }
            }
        };
        let mut store = Self {
            backend,
            session_id: session_id.to_string(),
            entries: Vec::new(),
            by_id: HashMap::new(),
            header: None,
            labels: HashMap::new(),
            leaf: None,
            revision: 0,
            write_error: None,
            current_model: None,
            current_thinking_level: None,
        };
        store.reload()?;
        let restored = store.restored_settings();
        store.current_model = restored.model;
        store.current_thinking_level = restored.thinking_level;
        Ok(store)
    }

    /// Why the session file last refused a write, if it did.
    ///
    /// Stays set until a write succeeds, so a caller polling this sees "the
    /// transcript is not being saved" as a state rather than as a moment.
    pub fn write_error(&self) -> Option<&str> {
        self.write_error.as_deref()
    }

    /// Fold the outcome of one write into [`Self::write_error`], logging a
    /// failure once per distinct cause rather than once per message.
    ///
    /// A session that cannot be written stays unwritable, so re-logging every
    /// turn buries the one line that explains it.
    pub(crate) fn record_write_result(&mut self, what: &str, result: &pi_session::Result<String>) {
        match result {
            Ok(_) => self.write_error = None,
            Err(error) => {
                let message = format!("{what}: {error}");
                if self.write_error.as_deref() != Some(message.as_str()) {
                    tracing::error!("session: write failed — {message}");
                }
                self.write_error = Some(message);
            }
        }
    }

    /// Fold the outcome of a `model_change` / `thinking_level_change` write
    /// into [`Self::write_error`]. A skipped repeat (empty id) is not a write
    /// and must neither set nor clear the error.
    pub(crate) fn record_selection_result(
        &mut self,
        what: &str,
        result: &pi_session::Result<String>,
    ) {
        if matches!(result, Ok(id) if id.is_empty()) {
            return;
        }
        self.record_write_result(what, result);
    }

    /// Append one entry, recording a failure rather than only logging it.
    pub(crate) fn append_checked(&mut self, entry: SessionEntry, what: &str) {
        let result = self.append(entry);
        self.record_write_result(what, &result);
    }

    /// The header a brand-new session file is stamped with.
    fn fresh_header(session_id: &str) -> SessionHeader {
        SessionHeader::new(
            session_id.to_string(),
            &std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        )
    }

    /// The file the transcript is being written to.
    pub fn path(&self) -> &Path {
        self.backend.path()
    }

    /// Re-point the mirror at another session file, in place.
    ///
    /// `/resume`, `/new`, `/fork` and `/clone` all replace the session the
    /// driver is attached to. The [`TranscriptWriter`] that puts turns on
    /// disk and the `ctx.sessionManager` bridge each hold a clone of the
    /// same `Arc<Mutex<TranscriptStore>>`, so swapping the `Arc` in
    /// `options` would leave both still appending into the session the user
    /// just navigated away from — the visible transcript would move and the
    /// file would not. Re-opening through the shared handle is what keeps
    /// the one mirror the one mirror.
    ///
    /// On failure the previous session is left attached and untouched: the
    /// new store is built first, so a path that cannot be opened degrades to
    /// "the old session keeps recording" rather than to a mirror with no
    /// backend.
    pub fn reopen(
        &mut self,
        path: impl AsRef<Path>,
        session_id: &str,
        kind: StorageKind,
    ) -> pi_session::Result<()> {
        // Flush the session being left first: the SQLite backend stages
        // rows in memory and would drop whatever the last frame had not
        // committed when the old store is replaced. JSONL commits on every
        // append, so this is a no-op there.
        self.commit()?;
        *self = Self::open_with_kind(path, session_id, kind)?;
        Ok(())
    }

    /// Re-read every stored entry into the mirror.
    ///
    /// The payload is reconstructed through [`pi_session::row_body`], the
    /// same translation `SessionWriter::append` uses, so a reloaded entry
    /// and a freshly appended one are the same bytes. The stored `id`,
    /// `parent_id` and `timestamp` come from the row rather than from the
    /// mapping, because the mapping stamps "now" and derives the id from
    /// the *next* sequence number — right for an append, wrong for a
    /// replay.
    fn reload(&mut self) -> pi_session::Result<()> {
        self.revision += 1;
        self.entries.clear();
        self.by_id.clear();
        self.header = None;
        self.labels.clear();
        self.leaf = None;

        match &self.backend {
            // SQLite stages rows, so the file on disk is the committed
            // state: reading it back is only correct between commits.
            TranscriptBackend::Sqlite { path, .. } => {
                let reader = SessionReader::open(path)?;
                for decoded in reader.iter_entries(&self.session_id)? {
                    let body = match row_body(&decoded.entry) {
                        Ok(body) => body,
                        // An entry this build cannot map is not a reason to
                        // lose the rest of the transcript.
                        Err(_) => continue,
                    };
                    let id = match decoded.entry_id.clone() {
                        Some(id) => id,
                        None => continue,
                    };
                    let staged = StagedEntry {
                        parent_id: decoded.parent_entry_id.clone(),
                        timestamp: decoded.timestamp,
                        type_: body.type_,
                        custom_type: body.custom_type,
                        payload: body.payload,
                        id: id.clone(),
                    };
                    if staged.type_ == "session" {
                        self.header = Some(staged);
                        continue;
                    }
                    self.index(staged);
                }
                // Upstream's loader re-anchors the leaf at the stored
                // pointer when a `/tree` move was persisted, and at the
                // last entry otherwise (`session-manager.ts:305-311`).
                self.leaf = reader
                    .session_leaf(&self.session_id)
                    .ok()
                    .flatten()
                    .filter(|id| self.by_id.contains_key(id))
                    .or_else(|| self.entries.last().map(|entry| entry.id.clone()));
            }
            // JSONL flushes every append, so the file *is* the mirror's
            // source of truth even mid-session.
            TranscriptBackend::Jsonl { path, .. } => {
                // Upgrade an older-version file and write it back (as
                // upstream does on load) before mirroring it.
                let _ = jsonl::migrate_in_place(path);
                let (header, wire, _) = jsonl::read_lines(path)
                    .map_err(|err| pi_session::SessionError::Other(err.to_string()))?;
                self.header = header.as_ref().map(jsonl_header_entry);
                for entry in &wire {
                    let Some(staged) = jsonl_wire_entry(entry) else {
                        continue;
                    };
                    self.index(staged);
                }
                // JSONL has no persisted leaf pointer: the file is
                // strictly linear except where a `/fork` copied a path, so
                // the tip is the last entry upstream would also pick.
                self.leaf = self.entries.last().map(|entry| entry.id.clone());
            }
        }
        self.replay_labels();
        Ok(())
    }

    /// Insert one staged entry into the mirror, keeping `by_id` in step.
    fn index(&mut self, staged: StagedEntry) {
        let index = self.entries.len();
        self.by_id.insert(staged.id.clone(), index);
        // Upstream advances the leaf on every append (`_appendEntry`,
        // `session-manager.ts:1060`): the newest entry is the active tip.
        // A `set_leaf` below moves it back deliberately.
        self.leaf = Some(staged.id.clone());
        self.entries.push(staged);
    }

    /// Rebuild the label map from the stored `label` entries.
    ///
    /// Labels are not a column: upstream models a label change as an entry
    /// of its own (`session-manager.ts:1246` `appendLabelChange`), so the
    /// map is a fold over the transcript, last write wins. Replaying it on
    /// reload is what makes `getLabel` correct for a resumed session
    /// rather than correct only for one this process wrote.
    fn replay_labels(&mut self) {
        for entry in &self.entries {
            if entry.type_ != "label" {
                continue;
            }
            let Some(target) = entry.payload.get("targetId").and_then(Value::as_str) else {
                continue;
            };
            let label = entry.payload.get("label").and_then(Value::as_str);
            match label {
                Some(text) if !text.is_empty() => {
                    self.labels
                        .insert(target.to_string(), (text.to_string(), entry.timestamp));
                }
                _ => {
                    self.labels.remove(target);
                }
            }
        }
    }

    /// Stage `entry`, mirror it, and return the id it was given.
    ///
    /// The mirror is updated from [`SessionWriter::preview`] rather than
    /// from a second mapping, so the row that will be committed and the row
    /// an extension reads are the same values by construction. The preview
    /// is taken **before** the append, which is what makes its id and
    /// parent correct: `append` assigns exactly those.
    pub fn append(&mut self, entry: SessionEntry) -> pi_session::Result<String> {
        let staged = match &mut self.backend {
            TranscriptBackend::Sqlite { writer, .. } => {
                if matches!(entry, SessionEntry::Header { .. }) {
                    // `append` routes a header to `write_header`, which owns
                    // the `sessions` row rather than an entry. The mirror
                    // keeps it separately for `getHeader()`.
                    let header = row_body(&entry)?;
                    self.header = Some(StagedEntry {
                        id: String::new(),
                        parent_id: None,
                        type_: "session".to_string(),
                        custom_type: header.custom_type,
                        timestamp: header.timestamp,
                        payload: header.payload,
                    });
                    writer.append(entry)?;
                    return Ok(String::new());
                }
                // The mirror is updated from `preview` rather than from a
                // second mapping, so the row that will be committed and the
                // row an extension reads are the same values by
                // construction. The preview is taken **before** the append,
                // which is what makes its id and parent correct: `append`
                // assigns exactly those.
                let staged = writer.preview(&entry)?;
                writer.append(entry)?;
                staged
            }
            TranscriptBackend::Jsonl { writer, .. } => {
                if matches!(entry, SessionEntry::Header { .. }) {
                    let header = match &entry {
                        SessionEntry::Header { id, created_at, .. } => SessionHeader {
                            id: id.clone(),
                            timestamp: created_at
                                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                            ..Self::fresh_header(id)
                        },
                        _ => unreachable!("matched above"),
                    };
                    // The header is the file's first line, written the
                    // moment the file is created; a later `append` of one
                    // would put a second `type: "session"` line in the
                    // middle of the transcript and upstream's reader would
                    // take whichever it saw last.
                    self.header = Some(jsonl_header_entry(&header));
                    let _ = writer;
                    return Ok(String::new());
                }
                let wire = writer
                    .append(&entry)
                    .map_err(|err| pi_session::SessionError::Other(err.to_string()))?;
                // `None`: a standalone `ToolCall`, which has no upstream
                // line (the call is inside the assistant message). The
                // mirror must not invent a node the file does not hold.
                let Some(wire) = wire else {
                    return Ok(String::new());
                };
                match jsonl_wire_entry(&wire) {
                    Some(staged) => staged,
                    None => return Ok(wire.id.unwrap_or_default()),
                }
            }
        };
        let id = staged.id.clone();
        self.index(staged);
        self.replay_labels();
        self.revision += 1;
        Ok(id)
    }

    /// `pi.setLabel(entryId, label)` — upstream's
    /// `SessionManager::appendLabelChange` (`session-manager.ts:1246`).
    ///
    /// Appends a `label` entry rather than mutating a row, because that is
    /// what upstream does and the session is append-only: the label history
    /// is part of the transcript, and a `/fork` past the label change must
    /// not carry the label with it.
    ///
    /// Errors when `entry_id` is not part of the session, with upstream's
    /// message — an extension that typos an id gets told so rather than
    /// silently labelling nothing.
    pub fn append_label(
        &mut self,
        entry_id: &str,
        label: Option<&str>,
    ) -> pi_session::Result<String> {
        if !self.by_id.contains_key(entry_id) {
            return Err(pi_session::SessionError::Other(format!(
                "Entry {entry_id} not found"
            )));
        }
        let body = json_label(entry_id, label);
        self.append(SessionEntry::Extension {
            extension: "label".to_string(),
            kind: "label".to_string(),
            payload: body,
        })
    }

    /// Record a model switch (`model_change`), so the other build resumes in
    /// the model the session was left in, and remember the provider for the
    /// `provider` / `api` fields of the assistant messages that follow.
    ///
    /// Upstream's `appendModelChange`. Call it when the user switches model,
    /// not on every turn: a repeated identical change is skipped.
    pub fn append_model_change(
        &mut self,
        provider: &str,
        model_id: &str,
    ) -> pi_session::Result<String> {
        self.select_model(provider, None, model_id)
    }

    /// [`Self::append_model_change`] that also tells the writer the model's
    /// API family (`Api::api_id`), for the `api` field of the assistant
    /// messages that follow. The hint is refreshed on every call, the entry
    /// only when the selection changed.
    pub fn select_model(
        &mut self,
        provider: &str,
        api: Option<&str>,
        model_id: &str,
    ) -> pi_session::Result<String> {
        if let TranscriptBackend::Jsonl { writer, .. } = &mut self.backend {
            writer.set_provider_hint(Some(provider.to_string()), api.map(str::to_string));
        }
        if self
            .current_model
            .as_ref()
            .is_some_and(|(p, m)| p == provider && m == model_id)
        {
            return Ok(String::new());
        }
        self.current_model = Some((provider.to_string(), model_id.to_string()));
        self.append(session_store::model_change_entry(provider, model_id))
    }

    /// Record a thinking-level change (`thinking_level_change`), upstream's
    /// `appendThinkingLevelChange`. A repeat of the current level is skipped.
    pub fn append_thinking_level_change(&mut self, level: &str) -> pi_session::Result<String> {
        if self.current_thinking_level.as_deref() == Some(level) {
            return Ok(String::new());
        }
        self.current_thinking_level = Some(level.to_string());
        self.append(session_store::thinking_level_change_entry(level))
    }

    /// The model and thinking level the stored session was left in, for a
    /// resume to restore (`SessionManager.buildSessionContext()`'s
    /// `model` / `thinkingLevel`). Read from the active branch of the mirror.
    pub fn restored_settings(&self) -> jsonl::SessionSettings {
        let mut settings = jsonl::SessionSettings::default();
        for entry in self.branch() {
            match entry.type_.as_str() {
                "thinking_level_change" => {
                    if let Some(level) = entry.payload.get("thinkingLevel").and_then(Value::as_str)
                    {
                        settings.thinking_level = Some(level.to_string());
                    }
                }
                "model_change" => {
                    let provider = entry.payload.get("provider").and_then(Value::as_str);
                    let model = entry.payload.get("modelId").and_then(Value::as_str);
                    if let (Some(provider), Some(model)) = (provider, model) {
                        settings.model = Some((provider.to_string(), model.to_string()));
                    }
                }
                "message" => {
                    let message = &entry.payload["message"];
                    if message.get("role").and_then(Value::as_str) == Some("assistant") {
                        let provider = message.get("provider").and_then(Value::as_str);
                        let model = message.get("model").and_then(Value::as_str);
                        if let (Some(provider), Some(model)) = (provider, model) {
                            settings.model = Some((provider.to_string(), model.to_string()));
                        }
                    }
                }
                _ => {}
            }
        }
        settings
    }

    /// Flush staged rows. Called on the frame path by the driver.
    pub fn commit(&self) -> pi_session::Result<usize> {
        match &self.backend {
            TranscriptBackend::Sqlite { writer, .. } => writer.commit(),
            // Every JSONL append already flushed, so there is nothing left
            // to make durable. Reporting a count here would be a number with
            // no meaning.
            TranscriptBackend::Jsonl { .. } => Ok(0),
        }
    }

    /// A version of everything the projection reads: entries, labels, and
    /// the header.
    ///
    /// Bumped by [`Self::append`], [`Self::append_label`] and
    /// [`Self::reload`]. The driver caches its per-frame projection on this
    /// number so a frame that changes nothing costs a read instead of a
    /// full tree walk and a deep copy of every entry.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The session's leaf — upstream's `getLeafId()`.
    ///
    /// The active pointer, not necessarily the newest entry: `/tree`
    /// moves it onto an earlier node and this returns *that*, which is what
    /// makes the branch and the next append follow the navigation.
    pub fn leaf_id(&self) -> Option<&str> {
        self.leaf.as_deref()
    }

    /// Move the active leaf onto `entry_id` (upstream `SessionManager::branch`).
    ///
    /// The stored entries are untouched — only the pointer the next append
    /// (and `getBranch` / `getLeafId`) follows. This moves **both** the
    /// mirror's pointer and the backend writer's cursor: a `/tree` that
    /// moved only one of them would show the navigation on screen while the
    /// next turn kept hanging off the branch the user navigated away from.
    ///
    /// Errors when `entry_id` is not part of the session, with upstream's
    /// message (`Entry <id> not found`).
    pub fn branch_to(&mut self, entry_id: &str) -> pi_session::Result<()> {
        if !self.by_id.contains_key(entry_id) {
            return Err(pi_session::SessionError::Other(format!(
                "Entry {entry_id} not found"
            )));
        }
        match &mut self.backend {
            TranscriptBackend::Sqlite { writer, .. } => {
                writer.set_leaf(&self.session_id, entry_id)?;
            }
            TranscriptBackend::Jsonl { writer, .. } => {
                writer.set_leaf(Some(entry_id.to_string()));
            }
        }
        self.leaf = Some(entry_id.to_string());
        self.revision += 1;
        Ok(())
    }

    /// Every entry except the header, oldest first.
    pub fn entries(&self) -> &[StagedEntry] {
        &self.entries
    }

    /// Root-to-leaf path, inclusive. Empty when the session has no leaf.
    ///
    /// Iterative and cycle-guarded: a session this writer produced cannot
    /// loop, but a hand-edited file can, and an extension asking for the
    /// branch of a corrupt session should get a truncated path rather than
    /// a hung TUI.
    pub fn branch(&self) -> Vec<&StagedEntry> {
        let mut path: Vec<&StagedEntry> = Vec::new();
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut cursor = self.leaf_id().and_then(|id| self.by_id.get(id)).copied();
        while let Some(index) = cursor {
            let entry = &self.entries[index];
            if !seen.insert(entry.id.as_str()) {
                break;
            }
            cursor = entry
                .parent_id
                .as_deref()
                .and_then(|id| self.by_id.get(id))
                .copied();
            path.push(entry);
        }
        path.reverse();
        path
    }

    /// The tree, reusing `pi_session`'s walk so orphan and cycle handling
    /// is the same code the `/tree` overlay already runs on.
    pub fn tree(&self) -> Vec<SessionTreeNode<StagedEntry>> {
        build_tree(self.entries.clone())
    }

    /// The label most recently set on `entry_id`.
    pub fn label(&self, entry_id: &str) -> Option<(&str, i64)> {
        self.labels
            .get(entry_id)
            .map(|(text, at)| (text.as_str(), *at))
    }

    /// Project the entry-tree half of `ctx.sessionManager`.
    pub fn project(&self) -> TranscriptProjection<'_> {
        TranscriptProjection {
            header: self.header.as_ref(),
            entries: &self.entries,
            branch: self.branch(),
            tree: self.tree(),
            context_entries: self.context_entries(),
            leaf_id: self.leaf_id(),
            labels: &self.labels,
        }
    }

    /// `buildContextEntries` (`session-manager.ts:418-454`): the leaf path
    /// with the newest compaction applied.
    ///
    /// A compaction replaces everything before it with its summary, except
    /// for the run of entries starting at `firstKeptEntryId`. The JSONL
    /// writer derives that id from the retained messages; a compaction whose
    /// kept range could not be located is written with its own id there and
    /// keeps no pre-compaction entries — the conservative reading, which
    /// shows the model less rather than more.
    fn context_entries(&self) -> Vec<&StagedEntry> {
        let path = self.branch();
        let Some(compaction) = path.iter().rev().find(|entry| entry.type_ == "compaction") else {
            return path;
        };
        let index = path
            .iter()
            .position(|entry| std::ptr::eq(*entry, *compaction))
            .unwrap_or(0);
        let first_kept = compaction
            .payload
            .get("firstKeptEntryId")
            .and_then(Value::as_str);

        let mut out: Vec<&StagedEntry> = vec![compaction];
        if let Some(first_kept) = first_kept {
            let mut found = false;
            for entry in &path[..index] {
                if entry.id == first_kept {
                    found = true;
                }
                // Upstream drops system messages from the kept range: the
                // prompt is rebuilt, not replayed from before the cut.
                let is_system = entry.type_ == "message"
                    && entry.payload["message"]["role"].as_str() == Some("system");
                if found && !is_system {
                    out.push(entry);
                }
            }
        }
        out.extend_from_slice(&path[index + 1..]);
        out
    }
}

/// The entry-tree projection, borrowed so the caller can hand each field
/// to [`pi_extensions::session_state::SessionInfo`] without cloning the
/// transcript twice.
pub struct TranscriptProjection<'a> {
    /// `getHeader()`.
    pub header: Option<&'a StagedEntry>,
    /// `getEntries()`.
    pub entries: &'a [StagedEntry],
    /// `getBranch()`.
    pub branch: Vec<&'a StagedEntry>,
    /// `getTree()`.
    pub tree: Vec<SessionTreeNode<StagedEntry>>,
    /// `buildContextEntries()`.
    pub context_entries: Vec<&'a StagedEntry>,
    /// `getLeafId()`.
    pub leaf_id: Option<&'a str>,
    /// Latest label per entry id.
    pub labels: &'a HashMap<String, (String, i64)>,
}

/// Milliseconds since the epoch as an ISO 8601 string, which is the wire
/// spelling upstream stores and the only one `new Date(...)` accepts.
fn iso(millis: i64) -> String {
    chrono::DateTime::from_timestamp_millis(millis)
        .map(|stamp| stamp.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

/// Turn a JSONL session header into the staged `session` entry the mirror
/// keeps for `getHeader()`.
///
/// The header is not an entry upstream either: `getEntries()` filters
/// `type === "session"` out, and the port had to keep that distinction, which
/// is why it is stored beside `entries` rather than inside it.
fn jsonl_header_entry(header: &SessionHeader) -> StagedEntry {
    let mut payload = serde_json::to_value(header).unwrap_or(Value::Null);
    if let Some(object) = payload.as_object_mut() {
        // The four base fields are supplied by `id`/`parent_id`/`timestamp`
        // below, and `type` by the staged entry, exactly as they are for a
        // row read out of SQLite.
        object.remove("type");
        object.remove("id");
        object.remove("timestamp");
    }
    StagedEntry {
        id: header.id.clone(),
        parent_id: None,
        type_: "session".to_string(),
        custom_type: None,
        timestamp: header.created_at_millis(),
        payload,
    }
}

/// Turn one JSONL line into the staged row the mirror stores.
///
/// `payload` is the whole line, minus the four base fields: that is the same
/// contract SQLite rows have (`payload` is the upstream v4 JSON body), and it
/// is what keeps `replay_labels` — which reads `targetId` / `label` off the
/// payload — and `context_entries` — which reads `firstKeptEntryId` — working
/// without a second, per-backend copy of either.
///
/// `None` for a line with no id: an entry the tree cannot address is an entry
/// no `/tree` navigation and no fork can reach, so it is not part of the
/// transcript.
fn jsonl_wire_entry(entry: &WireEntry) -> Option<StagedEntry> {
    let id = entry.id.clone()?;
    let mut payload = serde_json::to_value(entry).ok()?;
    if let Some(object) = payload.as_object_mut() {
        object.remove("type");
        object.remove("id");
        object.remove("parentId");
        object.remove("timestamp");
    }
    Some(StagedEntry {
        id,
        parent_id: entry.parent_id.clone(),
        type_: entry.kind.clone(),
        custom_type: entry.custom_type.clone(),
        timestamp: entry
            .timestamp
            .as_deref()
            .and_then(|stamp| chrono::DateTime::parse_from_rfc3339(stamp).ok())
            .map(|stamp| stamp.timestamp_millis())
            .unwrap_or_else(|| chrono::Utc::now().timestamp_millis()),
        payload,
    })
}

/// Project one staged row onto the wire shape.
///
/// The payload's own keys are spread at the top level, which is what
/// `#[serde(flatten)]` on [`TranscriptEntry`] does to them; the four base
/// fields are written over the top so a payload that happens to carry a
/// `type` or `id` key cannot shadow the entry's real identity.
pub fn transcript_entry(entry: &StagedEntry) -> TranscriptEntry {
    let mut fields = entry.payload.as_object().cloned().unwrap_or_default();
    fields.insert("id".to_string(), Value::String(entry.id.clone()));
    fields.insert(
        "parentId".to_string(),
        entry
            .parent_id
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    fields.insert("type".to_string(), Value::String(entry.type_.clone()));
    fields.insert("timestamp".to_string(), Value::String(iso(entry.timestamp)));
    if let Some(custom_type) = &entry.custom_type {
        fields.insert("customType".to_string(), Value::String(custom_type.clone()));
    }
    TranscriptEntry {
        id: entry.id.clone(),
        parent_id: entry.parent_id.clone(),
        kind: entry.type_.clone(),
        custom_type: entry.custom_type.clone(),
        timestamp: iso(entry.timestamp),
        fields,
    }
}

/// Project the tree, attaching each node's label.
pub fn transcript_tree(
    node: &SessionTreeNode<StagedEntry>,
    labels: &HashMap<String, (String, i64)>,
) -> TranscriptNode {
    TranscriptNode {
        entry: transcript_entry(&node.entry),
        children: node
            .children
            .iter()
            .map(|child| transcript_tree(child, labels))
            .collect(),
        label: labels.get(&node.entry.id).map(|(text, _)| text.clone()),
        label_timestamp: labels.get(&node.entry.id).map(|(_, at)| iso(*at)),
    }
}

fn json_label(target: &str, label: Option<&str>) -> Value {
    serde_json::json!({
        "targetId": target,
        "label": label,
    })
}

/// The half of an [`AgentEventHandler`] that writes a transcript.
///
/// A thin newtype so the store itself does not have to implement a trait
/// from `pi-tui`: the store is owned by the coding agent and the event
/// plumbing is a TUI concern, and keeping them apart is what lets the
/// store be unit-tested without an `App`.
pub struct TranscriptWriter {
    store: Arc<Mutex<TranscriptStore>>,
}

impl TranscriptWriter {
    /// Wrap a shared store for registration on an `App`.
    pub fn new(store: Arc<Mutex<TranscriptStore>>) -> Self {
        Self { store }
    }
}

impl AgentEventHandler for TranscriptWriter {
    fn on_user_message(&mut self, message: &Message) {
        let mut store = self.store.lock();
        store.append_checked(
            SessionEntry::UserMessage(message.clone()),
            "failed to append user message",
        );
    }

    fn on_assistant_message(&mut self, message: &AssistantMessage) {
        let mut store = self.store.lock();
        store.append_checked(
            SessionEntry::AssistantMessage(message.clone()),
            "failed to append assistant message",
        );
    }

    /// Record the tool result that answers a tool call. Without it a resumed
    /// session replays the call with no answer, and upstream's loader sees a
    /// dangling `toolCall`.
    fn on_tool_result(&mut self, result: &ToolResult, _duration_ms: u64) {
        let mut store = self.store.lock();
        store.append_checked(
            SessionEntry::ToolResult(result.clone()),
            "failed to append tool result",
        );
    }

    /// Record the `compaction` entry a finished compaction produced.
    ///
    /// The event is what makes this reachable at all: a compaction runs
    /// between turns, so no assistant or user message brackets it and the
    /// transcript would otherwise have no row for it — `/tree` would
    /// show a context that silently jumped, with nothing to explain it.
    ///
    /// `None` means the compaction failed. Nothing was appended then,
    /// and the mirror stays as it was: a placeholder entry would put a
    /// node in the tree that no navigation can reach and that
    /// `buildContextEntries` would then honour as a real cut.
    fn on_compaction_end(&mut self, entry: Option<&SessionEntry>) {
        let Some(entry) = entry else {
            return;
        };
        let mut store = self.store.lock();
        store.append_checked(entry.clone(), "failed to append compaction entry");
    }
}

use std::sync::Arc;

#[cfg(test)]
mod tests {
    /// A write failure has to be a *state* a caller can read, not a log line
    /// that scrolls past: the turn still completes, so the divergence between
    /// what the session remembers and what the file holds grows silently.
    /// Sticky, and cleared only by a write that lands.
    #[test]
    fn a_failed_write_sticks_until_one_lands() {
        let db = TempDb::new("write-error");
        let mut store = TranscriptStore::open(db.path(), "s1").expect("open");
        assert!(
            store.write_error().is_none(),
            "a healthy transcript has nothing to report"
        );

        store.record_write_result(
            "failed to append user message",
            &Err(pi_session::SessionError::Other("disk full".to_string())),
        );
        let reported = store
            .write_error()
            .expect("the failure is now queryable")
            .to_string();
        assert!(
            reported.contains("disk full"),
            "the cause has to survive to the reader: {reported}"
        );
        assert!(
            reported.contains("user message"),
            "and so does what was being written: {reported}"
        );

        // A second failure of the same kind does not change the state — the
        // point is that it stays one fact about the session, not a per-turn
        // event.
        store.record_write_result(
            "failed to append user message",
            &Err(pi_session::SessionError::Other("disk full".to_string())),
        );
        assert_eq!(store.write_error(), Some(reported.as_str()));

        // Recovery is what clears it.
        let result = store.append(SessionEntry::UserMessage(user("hi")));
        store.record_write_result("failed to append user message", &result);
        assert!(
            store.write_error().is_none(),
            "a write that lands is the only thing that clears the state"
        );
    }

    /// The projection revision moves when the mirror changes and holds
    /// still when it does not — which is the whole contract the driver's
    /// per-frame snapshot cache is built on.
    #[test]
    fn the_revision_tracks_mutations_only() {
        let db = TempDb::new("revision");
        let mut store = TranscriptStore::open(db.path(), "s1").expect("open");
        let before = store.revision();

        store
            .append(SessionEntry::UserMessage(user("hi")))
            .expect("append user");
        let after_entry = store.revision();
        assert_ne!(before, after_entry, "an append must move the revision");

        // A pure read holds it still.
        let _ = store.project();
        assert_eq!(store.revision(), after_entry);

        let entry_id = store.leaf_id().expect("the appended entry").to_string();
        store
            .append_label(&entry_id, Some("pinned"))
            .expect("append label");
        assert_ne!(
            store.revision(),
            after_entry,
            "a label append must move the revision too"
        );
    }
    use super::*;
    use pi_protocol::{Content, Role, Usage};
    use std::path::PathBuf;

    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    /// A temp directory that removes itself, so a failing assertion does not
    /// leave a database behind for the next run to trip over.
    struct TempDb(PathBuf);

    impl TempDb {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let unique = COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "pi-transcript-{tag}-{}-{unique}.sqlite",
                std::process::id()
            ));
            let _ = std::fs::remove_file(&path);
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
            let _ = std::fs::remove_file(self.0.with_extension("sqlite-wal"));
            let _ = std::fs::remove_file(self.0.with_extension("sqlite-shm"));
        }
    }

    fn user(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![Content::text(text)],
            model: None,
        }
    }

    fn assistant(text: &str) -> AssistantMessage {
        AssistantMessage {
            content: vec![Content::text(text)],
            stop_reason: pi_protocol::StopReason::Stop,
            usage: Usage::default(),
            model: "test-model".to_string(),
            error_message: None,
        }
    }

    #[test]
    fn appending_mirrors_what_it_stages() {
        let db = TempDb::new("mirror");
        let mut store = TranscriptStore::open(db.path(), "s1").expect("open");
        let first = store
            .append(SessionEntry::UserMessage(user("hi")))
            .expect("append user");
        let second = store
            .append(SessionEntry::AssistantMessage(assistant("hello")))
            .expect("append assistant");

        assert_ne!(first, second, "each entry gets its own id");
        assert_eq!(store.entries().len(), 2);
        assert_eq!(store.leaf_id(), Some(second.as_str()));
        // The mirror's parent link is the *previous* entry, which is what
        // makes `getBranch()` a path rather than a flat list.
        assert_eq!(
            store.entries()[1].parent_id.as_deref(),
            Some(first.as_str())
        );
        assert_eq!(store.entries()[0].parent_id, None);
    }

    #[test]
    fn reopening_reads_back_what_was_written() {
        let db = TempDb::new("reload");
        {
            let mut store = TranscriptStore::open(db.path(), "s1").expect("open");
            store
                .append(SessionEntry::UserMessage(user("hi")))
                .expect("append");
            store
                .append(SessionEntry::AssistantMessage(assistant("hello")))
                .expect("append");
            store.commit().expect("commit");
        }

        // The load-bearing case: a session resumed with `--continue` has
        // everything on disk and nothing in memory, and a mirror that
        // started empty would report `getEntries() === []` for a session
        // with messages in it.
        let store = TranscriptStore::open(db.path(), "s1").expect("reopen");
        assert_eq!(store.entries().len(), 2);
        assert_eq!(
            store.leaf_id(),
            store.entries().last().map(|e| e.id.as_str())
        );
        let branch = store.branch();
        assert_eq!(branch.len(), 2);
        assert_eq!(branch[0].parent_id, None);
        assert_eq!(branch[1].parent_id.as_deref(), Some(branch[0].id.as_str()));
        // The payload is rebuilt through the same mapping `append` uses, so
        // a reloaded entry is byte-identical to a fresh one.
        assert_eq!(store.entries()[0].type_, "message");
        assert!(store.entries()[0]
            .payload
            .get("message")
            .is_some_and(|message| message["role"] == "user"));
    }

    #[test]
    fn a_second_append_after_reload_continues_the_chain() {
        let db = TempDb::new("continue");
        {
            let mut store = TranscriptStore::open(db.path(), "s1").expect("open");
            store
                .append(SessionEntry::UserMessage(user("one")))
                .expect("append");
            store.commit().expect("commit");
        }
        let mut store = TranscriptStore::open(db.path(), "s1").expect("reopen");
        let added = store
            .append(SessionEntry::UserMessage(user("two")))
            .expect("append");
        // The `trg_entries_validate` trigger aborts on a missing parent, so
        // a reload that forgot the chain would fail here rather than
        // silently orphan the new row.
        assert_eq!(store.entries()[1].parent_id.as_deref(), Some("e1"));
        assert_eq!(store.leaf_id(), Some(added.as_str()));
        store.commit().expect("commit");
    }

    #[test]
    fn labels_are_entries_and_survive_a_reload() {
        let db = TempDb::new("label");
        {
            let mut store = TranscriptStore::open(db.path(), "s1").expect("open");
            let target = store
                .append(SessionEntry::UserMessage(user("hi")))
                .expect("append");
            store
                .append_label(&target, Some("check this"))
                .expect("label");
            assert_eq!(
                store.label(&target).map(|(text, _)| text),
                Some("check this")
            );
            store.commit().expect("commit");
        }

        // The label map is a fold over the transcript, so a resumed session
        // has to rebuild it — otherwise `getLabel` is correct only for a
        // session this process wrote.
        let store = TranscriptStore::open(db.path(), "s1").expect("reopen");
        let target = store.entries()[0].id.clone();
        assert_eq!(
            store.label(&target).map(|(text, _)| text),
            Some("check this")
        );

        // The tree carries it, which is where `getLabel` reads from.
        let tree = store.tree();
        assert_eq!(tree.len(), 1);
        assert_eq!(
            store.labels.get(&target).map(|(text, _)| text.as_str()),
            Some("check this")
        );
    }

    #[test]
    fn clearing_a_label_removes_it() {
        let db = TempDb::new("clear-label");
        let mut store = TranscriptStore::open(db.path(), "s1").expect("open");
        let target = store
            .append(SessionEntry::UserMessage(user("hi")))
            .expect("append");
        store.append_label(&target, Some("first")).expect("label");
        store.append_label(&target, None).expect("clear");
        assert_eq!(store.label(&target), None, "an undefined label clears");
    }

    #[test]
    fn labelling_an_unknown_entry_is_an_error_naming_the_entry() {
        let db = TempDb::new("bad-label");
        let mut store = TranscriptStore::open(db.path(), "s1").expect("open");
        let error = store
            .append_label("e999", Some("nope"))
            .expect_err("unknown entry must fail");
        // Upstream's message (`session-manager.ts:1247`), because an
        // extension that typos an id needs to see which id was wrong.
        assert!(
            error.to_string().contains("Entry e999 not found"),
            "unexpected message: {error}"
        );
    }

    #[test]
    fn context_entries_keep_the_newest_compaction_and_what_follows() {
        let db = TempDb::new("compaction");
        let mut store = TranscriptStore::open(db.path(), "s1").expect("open");
        for text in ["one", "two"] {
            store
                .append(SessionEntry::UserMessage(user(text)))
                .expect("append");
        }
        store
            .append(SessionEntry::Compaction {
                summary: "earlier chat".to_string(),
                retained_tail: Vec::new(),
                tokens_before: 1200,
                usage: None,
                details: None,
            })
            .expect("compaction");
        store
            .append(SessionEntry::UserMessage(user("three")))
            .expect("append");

        let ids: Vec<String> = store
            .context_entries()
            .iter()
            .map(|entry| entry.id.clone())
            .collect();
        assert_eq!(ids.len(), 2, "the compaction plus the entry after it");
        assert_eq!(store.context_entries()[0].type_, "compaction");
        assert!(store.context_entries()[1].payload["message"].is_object());
    }

    #[test]
    fn context_entries_are_the_whole_branch_without_a_compaction() {
        let db = TempDb::new("no-compaction");
        let mut store = TranscriptStore::open(db.path(), "s1").expect("open");
        for text in ["one", "two", "three"] {
            store
                .append(SessionEntry::UserMessage(user(text)))
                .expect("append");
        }
        assert_eq!(store.context_entries().len(), 3);
    }

    #[test]
    fn the_projection_fills_every_entry_tree_field() {
        let db = TempDb::new("project");
        let mut store = TranscriptStore::open(db.path(), "s1").expect("open");
        store
            .append(SessionEntry::UserMessage(user("one")))
            .expect("append");
        store
            .append(SessionEntry::AssistantMessage(assistant("two")))
            .expect("append");

        let projection = store.project();
        assert_eq!(
            projection.leaf_id,
            store.entries().last().map(|e| e.id.as_str())
        );
        assert_eq!(projection.entries.len(), 2);
        assert_eq!(projection.branch.len(), 2);
        assert_eq!(projection.tree.len(), 1);
        assert_eq!(projection.context_entries.len(), 2);

        // The wire entry spreads the variant data and keeps the four base
        // fields, with the base fields winning a collision.
        let wire = transcript_entry(&store.entries()[0]);
        assert_eq!(wire.kind, "message");
        assert_eq!(wire.parent_id, None);
        assert_eq!(wire.fields["id"], serde_json::json!("e1"));
        assert_eq!(wire.fields["type"], serde_json::json!("message"));
        assert!(
            wire.timestamp.ends_with('Z'),
            "ISO 8601: {}",
            wire.timestamp
        );
    }

    #[test]
    fn the_event_writer_appends_both_roles() {
        let db = TempDb::new("events");
        let store = Arc::new(Mutex::new(
            TranscriptStore::open(db.path(), "s1").expect("open"),
        ));
        let mut writer = TranscriptWriter::new(store.clone());
        writer.on_user_message(&user("hi"));
        writer.on_assistant_message(&assistant("hello"));
        writer.on_user_message(&user("and again"));

        let store = store.lock();
        assert_eq!(store.entries().len(), 3);
        // The assistant message has to come from `MessageEnd`, not from the
        // agent's log: `pi_protocol::Message` has no `stop_reason` and no
        // `usage`, so re-deriving one would write a transcript claiming
        // every turn stopped for `stop` at zero tokens.
        let assistant_payload = &store.entries()[1].payload;
        assert_eq!(assistant_payload["message"]["stopReason"], "stop");
    }

    /// A compaction is the only turn boundary with no message on either
    /// side, so nothing but the `CompactionEnd` event can put it in the
    /// transcript — and `/tree` and `--continue` are both wrong without
    /// the row.
    #[test]
    fn a_finished_compaction_becomes_an_entry() {
        let db = TempDb::new("compaction");
        let store = Arc::new(Mutex::new(
            TranscriptStore::open(db.path(), "s1").expect("open"),
        ));
        let mut writer = TranscriptWriter::new(store.clone());
        writer.on_user_message(&user("hi"));
        writer.on_compaction_end(Some(&SessionEntry::Compaction {
            summary: "so far: greetings".into(),
            retained_tail: Vec::new(),
            tokens_before: 4096,
            usage: None,
            details: None,
        }));

        let store = store.lock();
        assert_eq!(store.entries().len(), 2);
        let compaction = &store.entries()[1];
        assert_eq!(compaction.type_, "compaction");
        // `context_entries` is what the next prompt is built from, so a
        // compaction row it cannot see would leave the model reading the
        // pre-compaction history the summary replaced.
        let context = store.context_entries();
        assert_eq!(context.len(), 1);
        assert_eq!(context[0].id, compaction.id);
    }

    /// A temp *file* under a temp directory, for the JSONL backend.
    ///
    /// Separate from [`TempDb`] because the two backends need differently
    /// named files and a JSONL session must not accidentally be opened as a
    /// database.
    struct TempJsonl(std::path::PathBuf);

    impl TempJsonl {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let unique = COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
            let directory = std::env::temp_dir().join(format!(
                "pi-transcript-jsonl-{tag}-{}-{unique}",
                std::process::id()
            ));
            let _ = std::fs::create_dir_all(&directory);
            Self(directory.join("session.jsonl"))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempJsonl {
        fn drop(&mut self) {
            if let Some(parent) = self.0.parent() {
                let _ = std::fs::remove_dir_all(parent);
            }
        }
    }

    fn open_jsonl(path: &Path, session_id: &str) -> TranscriptStore {
        TranscriptStore::open_with_kind(path, session_id, crate::session_store::StorageKind::Jsonl)
            .expect("open jsonl")
    }

    /// The mirror has to work identically on the default backend: the
    /// projections come from the in-memory list, but the ids, parents and
    /// payloads come from the file, and a JSONL line spells those very
    /// differently from a SQLite row.
    #[test]
    fn a_jsonl_session_round_trips_through_the_mirror() {
        let file = TempJsonl::new("roundtrip");
        let first;
        let second;
        {
            let mut store = open_jsonl(file.path(), "s1");
            first = store
                .append(SessionEntry::UserMessage(user("hi")))
                .expect("user");
            second = store
                .append(SessionEntry::AssistantMessage(assistant("hello")))
                .expect("assistant");
            store.commit().expect("commit");
        }

        let store = open_jsonl(file.path(), "s1");
        assert_eq!(store.entries().len(), 2);
        assert_eq!(store.leaf_id(), Some(second.as_str()));
        let branch = store.branch();
        assert_eq!(branch.len(), 2);
        assert_eq!(branch[0].id, first);
        assert_eq!(branch[0].parent_id, None);
        assert_eq!(branch[1].parent_id.as_deref(), Some(first.as_str()));
        // The payload is the line itself, so the fields a projection reads
        // (`message.role`, `stopReason`) are where the SQLite side has them.
        assert_eq!(store.entries()[0].payload["message"]["role"], "user");
        assert_eq!(store.entries()[1].payload["message"]["stopReason"], "stop");
        assert_eq!(store.tree().len(), 1, "one root, one child");
    }

    /// The header is not an entry, on either backend: `getEntries()` must not
    /// return it, and `getHeader()` must.
    #[test]
    fn the_jsonl_header_is_kept_beside_the_entries() {
        let file = TempJsonl::new("header");
        let store = open_jsonl(file.path(), "s1");
        let header = store.header.as_ref().expect("header");
        assert_eq!(header.type_, "session");
        assert!(store.entries().is_empty());
        assert_eq!(header.id, "s1");
    }

    /// A label is an entry on both backends, so a reloaded JSONL session has
    /// to rebuild the same label map a reloaded database does.
    #[test]
    fn jsonl_labels_survive_a_reload() {
        let file = TempJsonl::new("labels");
        let target;
        {
            let mut store = open_jsonl(file.path(), "s1");
            target = store
                .append(SessionEntry::UserMessage(user("hi")))
                .expect("user");
            store.append_label(&target, Some("check")).expect("label");
        }
        let store = open_jsonl(file.path(), "s1");
        assert_eq!(store.label(&target).map(|(text, _)| text), Some("check"));
    }

    /// The cut a compaction marks has to survive a reload: `context_entries`
    /// reads `firstKeptEntryId` off the payload, and on the JSONL side that
    /// payload is the line, not a decoded struct.
    #[test]
    fn a_jsonl_compaction_still_bounds_the_context() {
        let file = TempJsonl::new("compaction");
        let mut store = open_jsonl(file.path(), "s1");
        store
            .append(SessionEntry::UserMessage(user("one")))
            .expect("one");
        store
            .append(SessionEntry::UserMessage(user("two")))
            .expect("two");
        store
            .append(SessionEntry::Compaction {
                summary: "earlier".into(),
                retained_tail: Vec::new(),
                tokens_before: 900,
                usage: None,
                details: None,
            })
            .expect("compaction");
        store
            .append(SessionEntry::UserMessage(user("three")))
            .expect("three");

        let store = open_jsonl(file.path(), "s1");
        let context = store.context_entries();
        assert_eq!(context.len(), 2, "the compaction plus what follows");
        assert_eq!(context[0].type_, "compaction");
        assert_eq!(context[0].payload["summary"], "earlier");
    }

    /// The file has to be an upstream session, not this port's private
    /// shape: a leading `{"type":"session"}` line, then one `message` line
    /// per entry — that is what makes `--continue` and the TS build able to
    /// find it at all.
    #[test]
    fn the_written_file_is_an_upstream_jsonl_session() {
        let file = TempJsonl::new("shape");
        let mut store = open_jsonl(file.path(), "s1");
        store
            .append(SessionEntry::UserMessage(user("hi")))
            .expect("user");
        store.commit().expect("commit");

        let raw = std::fs::read_to_string(file.path()).expect("read");
        let lines: Vec<serde_json::Value> = raw
            .lines()
            .map(|line| serde_json::from_str(line).expect("json line"))
            .collect();
        assert_eq!(lines[0]["type"], "session");
        assert_eq!(lines[0]["version"], 3);
        assert_eq!(lines[0]["id"], "s1");
        assert_eq!(lines[1]["type"], "message");
        assert_eq!(lines[1]["message"]["role"], "user");
        assert!(lines[1]["id"].is_string());
        assert_eq!(lines[1]["parentId"], serde_json::Value::Null);
    }

    /// A compaction that failed wrote nothing, so the transcript must not
    /// claim otherwise: a placeholder row would be honoured by
    /// `context_entries` as a real cut.
    #[test]
    fn a_failed_compaction_leaves_no_entry() {
        let db = TempDb::new("compaction-failed");
        let store = Arc::new(Mutex::new(
            TranscriptStore::open(db.path(), "s1").expect("open"),
        ));
        let mut writer = TranscriptWriter::new(store.clone());
        writer.on_user_message(&user("hi"));
        writer.on_compaction_end(None);

        let store = store.lock();
        assert_eq!(store.entries().len(), 1);
        assert_eq!(store.context_entries().len(), 1);
    }
}
