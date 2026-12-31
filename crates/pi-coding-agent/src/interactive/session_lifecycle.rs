//! Session attach / branch / name plumbing.
//!
//! Migrated from `interactive.rs` on 2026-09-26 (PR7 of the M1 single-file
//! split; see `scripts/architecture_no_regression.sh`).
//!
//! Every function here is a verb on the driver's *current* session:
//! resume, fork, clone, /new, /name, and the helpers they all funnel
//! through (`attach_session`, `session_directory`, the entry ↔ message
//! converters). The picker / refresh code that depends on the tree and
//! fork selector helpers (still part of the pre-existing baseline
//! gaps from task #11 — `tree_selector_with`, `fork_selector`,
//! `build_session_selector`) stays in `mod.rs` for now and will move
//! when those helpers land.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use pi_agent_core::Agent;
use pi_protocol::{
    BashExecutionMessage, Content, ExtensionEvent, SessionBeforeSwitchReason,
    SessionShutdownReason, SessionStartReason,
};
use pi_session::SessionEntry;
use pi_tui::app::App;
use pi_tui::message::MessageItem;
use tokio::sync::Mutex as AsyncMutex;

use crate::commands::session::new_session_id;
use crate::commands::tree::CreatedSession;

use super::{deliver_extension_event, extension_veto, InteractiveOptions};

/// Upstream `emitSessionShutdownEvent` for a session replacement: the old
/// session's extensions flush state, told which file replaces it. Returns the
/// file being left, which the matching `session_start` reports.
async fn announce_session_leaving(
    options: &InteractiveOptions,
    reason: SessionShutdownReason,
    target: &Path,
) -> Option<String> {
    let previous = options
        .session_database
        .as_ref()
        .map(|path| path.display().to_string());
    if let Some(runtime) = options.extensions.as_ref() {
        runtime
            .deliver_event(&ExtensionEvent::SessionShutdown {
                reason,
                target_session_file: Some(target.display().to_string()),
            })
            .await;
    }
    previous
}

/// Upstream `session_start` for the replacement session, after it is attached.
async fn announce_session_arrived(
    options: &InteractiveOptions,
    reason: SessionStartReason,
    previous: Option<String>,
) {
    if let Some(runtime) = options.extensions.as_ref() {
        runtime
            .deliver_event(&ExtensionEvent::session_start_with(reason, previous))
            .await;
    }
}

/// Attach the TUI to a stored session picked from `/resume`.
///
/// Restores the transcript (the rendered view *and* the agent's model
/// context), the session identity and its `/name`, so a named session
/// keeps its name across a resume.
pub(super) async fn resume_session(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
    session_id: &str,
) {
    let Some(directory) = session_directory(options) else {
        app.info("/resume: session directory not configured".to_string());
        return;
    };
    let reference = match crate::list_resumable(&directory) {
        Ok(refs) => refs.into_iter().find(|r| r.session_id == session_id),
        Err(err) => {
            app.info(format!("/resume: {err}"));
            return;
        }
    };
    let Some(reference) = reference else {
        app.info(format!("/resume: session {session_id} not found"));
        return;
    };
    let entries = match crate::session_store::read_session(&reference.database) {
        Ok(Some((_, entries))) => entries,
        Ok(None) => {
            app.info(format!(
                "/resume: {} holds no session",
                reference.database.display()
            ));
            return;
        }
        Err(err) => {
            app.info(format!("/resume: {err}"));
            return;
        }
    };
    // Upstream `session_before_switch` for a resume (`reason: "resume"`),
    // fired once the target exists so a handler sees its file.
    if extension_veto(
        options.extensions.as_ref(),
        ExtensionEvent::SessionBeforeSwitch {
            reason: SessionBeforeSwitchReason::Resume,
            target_session_file: Some(reference.database.display().to_string()),
        },
    )
    .await
    {
        app.info("/resume: cancelled by an extension".to_string());
        return;
    }
    // A resumed session is opened with its *own* backend, not the one
    // `--storage` would use for a new session: the file that was named
    // decides.
    let previous =
        announce_session_leaving(options, SessionShutdownReason::Resume, &reference.database).await;
    options.storage = reference.kind;
    let name = crate::session_store::session_name(&reference.database, session_id);
    let attached = attach_loaded(
        app,
        agent,
        options,
        reference.database,
        session_id,
        name,
        &entries,
    )
    .await;
    if attached.is_ok() {
        announce_session_arrived(options, SessionStartReason::Resume, previous).await;
    }
    match attached {
        Ok(Some(name)) => app.info(format!("Resumed session {session_id} ({name})")),
        Ok(None) => app.info(format!("Resumed session {session_id}")),
        Err(err) => app.info(format!("/resume: {err}")),
    }
}

/// Attach the TUI to a session whose entries are already in memory.
///
/// The entries arrive already decoded because the two backends decode them
/// very differently (a SQLite row carries its payload as a string column, a
/// JSONL line *is* the payload) and every caller above this point has
/// already had to read the file to find out which session it holds. Reading
/// it a second time here would be a second chance to disagree about what the
/// session contains.
pub(super) async fn attach_loaded(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
    database: PathBuf,
    session_id: &str,
    name: Option<String>,
    entries: &[SessionEntry],
) -> anyhow::Result<Option<String>> {
    let messages = crate::session_store::entries_to_messages(entries);

    app.messages_mut().clear();
    for entry in entries {
        if let Some(item) = entry_to_item(entry) {
            app.messages_mut().push(item);
        }
    }
    agent.lock().await.state_mut().messages = messages;

    // The live transcript has to follow the driver onto the new session.
    // The event handler and the `ctx.sessionManager` bridge hold clones of
    // the store this `options` published, so re-pointing the shared mirror
    // in place is what makes the next turn land in the file the user just
    // attached to instead of the one they left.
    if let Some(store) = options.session_transcript.as_ref() {
        let kind = crate::session_store::kind_of(&database).unwrap_or(options.storage);
        if let Err(err) = store.lock().reopen(&database, session_id, kind) {
            app.info(format!("session: could not attach transcript: {err}"));
        }
    }

    // Resume in the model / thinking level the session was left in. After
    // the reopen, so the mirror's "already recorded" state is the file's.
    let settings = match options.session_transcript.as_ref() {
        Some(store) => store.lock().restored_settings(),
        None => crate::session_store::read_session_settings(&database).unwrap_or_default(),
    };
    if let Some(warning) = restore_session_selection(app, agent, options, &settings).await {
        app.info(warning);
    }

    options.session_id = session_id.to_string();
    options.session_name = name.clone();
    options.session_database = Some(database);
    options.session_leaf = None;
    app.set_session_id(session_id);
    app.set_session_name(name.clone());
    super::sync_session_environment(options, agent).await;
    Ok(name)
}

/// Switch the agent to the model and thinking level a resumed session was
/// left in (upstream `createAgentSession`: restore the model only when it
/// still exists and has credentials, else keep the current one and say so).
///
/// Returns the warning to show when the saved model could not be restored.
async fn restore_session_selection(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &InteractiveOptions,
    settings: &crate::session_store::jsonl::SessionSettings,
) -> Option<String> {
    let mut warning = None;
    let mut switched = false;
    if let Some((provider, model_id)) = settings.model.as_ref() {
        let current = {
            let guard = agent.lock().await;
            (guard.model().provider.0.clone(), guard.model().id.clone())
        };
        if current != (provider.clone(), model_id.clone()) {
            let found = options
                .models
                .get_model(&pi_protocol::ProviderId::new(provider.as_str()), model_id)
                .cloned();
            let usable = found.filter(|model| {
                options
                    .router
                    .as_ref()
                    .is_none_or(|router| router.require(model).is_ok())
            });
            match usable {
                Some(model) => {
                    let mut guard = agent.lock().await;
                    app.queue_model_switch(&mut guard, model);
                    super::sync_status_metrics(app, options, guard.model());
                    switched = true;
                }
                None => {
                    warning = Some(format!(
                        "Could not restore model {provider}/{model_id}. Using {}/{}",
                        current.0, current.1
                    ));
                }
            }
        }
    }
    let saved_level = settings
        .thinking_level
        .as_deref()
        .and_then(crate::thinking::parse_thinking_level);
    let mut guard = agent.lock().await;
    match saved_level {
        Some(level) => {
            let supports = crate::thinking::model_supports_thinking(guard.model());
            let level = crate::thinking::clamp_thinking_level(supports, level);
            guard.set_thinking_level(level);
            app.set_thinking_supported(supports);
            app.set_thinking_level(level);
        }
        None if switched => super::sync_thinking_for_model(app, &mut guard),
        None => {}
    }
    warning
}

/// Record the model and thinking level the agent is on in the session file.
///
/// The one place interactive mode writes `model_change` /
/// `thinking_level_change`: the frame loop calls it, so `/model`, Ctrl+P, the
/// settings panel, `/thinking`, extensions, `/new` and a resume all end up in
/// the file without each of them knowing about it. The store skips a
/// selection it already holds, so a quiet frame writes nothing. Skipped while
/// a turn holds the agent (a change cannot land mid-turn, and the next frame
/// sees it).
pub(super) fn record_session_selection(
    app: &App,
    agent: &Arc<AsyncMutex<Agent>>,
    store: &parking_lot::Mutex<crate::session_transcript::TranscriptStore>,
) {
    let Ok(guard) = agent.try_lock() else {
        return;
    };
    let model = guard.model();
    let mut store = store.lock();
    let model_result = store.select_model(&model.provider.0, Some(model.api.api_id()), &model.id);
    store.record_selection_result("model_change", &model_result);
    let level_result = store.append_thinking_level_change(app.thinking_level().as_str());
    store.record_selection_result("thinking_level_change", &level_result);
}

/// The directory session files live in, when one is configured.
///
/// Carried on the options rather than borrowed from a writer, so attaching to
/// an existing session and creating a new one read the same one place.
pub(super) fn session_directory(options: &InteractiveOptions) -> Option<PathBuf> {
    options.session_dir.clone()
}

/// Point the TUI and the agent at the session stored in `path`.
///
/// The one entry point for every session replacement — `/resume`,
/// `/fork`, `/clone`, `ctx.switchSession` — so a resumed and a freshly
/// branched session cannot behave differently. Returns the session's
/// display name when it has one.
pub(super) async fn attach_session(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
    path: PathBuf,
    session_id: &str,
) -> anyhow::Result<Option<String>> {
    let (_, entries) = crate::session_store::read_session(&path)
        .map_err(anyhow::Error::msg)?
        .ok_or_else(|| anyhow::anyhow!("session file {} holds no session", path.display()))?;
    // The attached file's own backend is the one to keep writing with: a
    // `.sqlite` session resumed under `--storage jsonl` must not start
    // appending JSONL lines into a database.
    if let Some(kind) = crate::session_store::kind_of(&path) {
        options.storage = kind;
    }
    let name = crate::session_store::session_name(&path, session_id);
    attach_loaded(app, agent, options, path, session_id, name, &entries).await
}

/// Open the session file the driver is currently attached to.
///
/// Returns the path and the entries already decoded, whichever backend wrote
/// them — `/tree`, `/fork` and `/clone` all read the same way, so a JSONL
/// session navigates exactly like a SQLite one.
pub(super) fn open_current_session(
    app: &mut App,
    options: &InteractiveOptions,
    verb: &str,
) -> Option<(PathBuf, pi_session::SessionStore)> {
    let Some(database) = options.session_database.clone() else {
        app.info(format!("{verb}: no session configured"));
        return None;
    };
    match crate::commands::tree::load(&database) {
        Ok(store) => Some((database, store)),
        Err(err) => {
            app.info(format!("{verb}: {err}"));
            None
        }
    }
}

/// Attach the TUI to a freshly created `/fork` or `/clone` session so the
/// user keeps going in the new branch (upstream replaces the runtime).
/// `ctx.switchSession(sessionPath)` — attach the session stored in `path`.
///
/// The ctx member takes a *file* (`types.ts:382-386`) where `/resume` takes
/// an id and searches the directory; both end at [`attach_session`], so the
/// only work here is turning one into the other. A file that holds no
/// session is an error rather than a silent no-op: an extension that
/// switched and then read the transcript must not still be looking at the
/// old one.
pub(super) async fn switch_session(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
    path: std::path::PathBuf,
) -> Result<SessionOutcome, String> {
    let session_id = crate::session_store::latest_session_id(&path)
        .map_err(|err| err.to_string())?
        .ok_or_else(|| format!("session file {} holds no session", path.display()))?;
    let previous = announce_session_leaving(options, SessionShutdownReason::Resume, &path).await;
    attach_session(app, agent, options, path, &session_id)
        .await
        .map_err(|err| err.to_string())?;
    announce_session_arrived(options, SessionStartReason::Resume, previous).await;
    Ok(SessionOutcome::Done)
}

pub(super) async fn clone_into_new_session(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
    created: CreatedSession,
) {
    let previous =
        announce_session_leaving(options, SessionShutdownReason::Fork, &created.path).await;
    match attach_session(app, agent, options, created.path, &created.session_id).await {
        Ok(_) => {
            announce_session_arrived(options, SessionStartReason::Fork, previous).await;
            app.info(format!(
                "Session branched into {} ({} entries)",
                created.session_id, created.entries
            ));
        }
        Err(err) => app.info(format!("session {}: {err}", created.session_id)),
    }
}

/// Start a fresh session: open a new upstream-v4 session file, reset the
/// agent + view state and point the driver at the new identity.
///
/// This is what both `/new` and `app.session.new` run. It differs from
/// `/clear`, which only clears the message view and keeps the session.
/// How a session replacement ended.
///
/// `ctx.newSession()` and friends resolve `{cancelled: boolean}`
/// (`types.ts:363-388`), and the distinction is the whole point of that
/// member: `Cancelled` is a user or an extension backing out, `Err` is the
/// session being unable to do it at all. Collapsing the two would tell an
/// extension the user declined a switch that never had a chance to happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionOutcome {
    /// The replacement happened.
    Done,
    /// A handler vetoed it, or the user backed out.
    Cancelled,
}

pub(super) async fn start_new_session(
    app: &mut App,
    agent: &Arc<AsyncMutex<Agent>>,
    options: &mut InteractiveOptions,
) -> Result<SessionOutcome, String> {
    // Upstream `session_before_switch`: fired before the current session is
    // replaced, and a handler may veto it (`session_before_switch`).
    if extension_veto(
        options.extensions.as_ref(),
        ExtensionEvent::SessionBeforeSwitch {
            reason: SessionBeforeSwitchReason::New,
            target_session_file: None,
        },
    )
    .await
    {
        app.info("/new: cancelled by an extension".to_string());
        return Ok(SessionOutcome::Cancelled);
    }
    let Some(directory) = session_directory(options) else {
        app.info("/new: session directory not configured".to_string());
        return Err("the session directory is not configured".to_string());
    };
    let id = new_session_id();
    let path = directory.join(crate::session_store::session_file_name(
        options.storage,
        &crate::session_store::iso_timestamp_now(),
        &id,
    ));
    if let Err(err) = write_new_session_file(&path, &id, options.storage) {
        app.info(format!("/new: could not create session file: {err}"));
        return Err(err.to_string());
    }

    let previous = announce_session_leaving(options, SessionShutdownReason::New, &path).await;
    app.messages_mut().clear();
    // A new session starts with an empty composer: the previous draft's text
    // and any image chips belong to the old session.
    app.clear_composer();
    agent.lock().await.state_mut().messages.clear();

    // A `/new` must not keep appending into the session that was just
    // abandoned: the shared mirror moves to the freshly created file so the
    // next turn is recorded in it.
    if let Some(store) = options.session_transcript.as_ref() {
        if let Err(err) = store.lock().reopen(&path, &id, options.storage) {
            app.info(format!("session: could not attach transcript: {err}"));
        }
    }

    options.session_id = id.clone();
    options.session_name = None;
    options.session_database = Some(path);
    app.set_session_id(id.clone());
    app.set_session_name(None);
    super::sync_session_environment(options, agent).await;
    announce_session_arrived(options, SessionStartReason::New, previous).await;
    app.info(format!("Started new session {id}"));
    Ok(SessionOutcome::Done)
}

/// Create a session file in `kind`'s format and stamp its header.
///
/// Goes through [`crate::session_store`] rather than [`SessionWriter`]
/// directly, because the header has to be written the way *that* backend
/// spells it: a `type: "session"` first line for JSONL, a `sessions` row for
/// SQLite. Hand-rolling either is how the two would drift.
pub(super) fn write_new_session_file(
    path: &Path,
    session_id: &str,
    kind: crate::session_store::StorageKind,
) -> anyhow::Result<()> {
    let header = crate::session_store::SessionHeader::new(
        session_id.to_string(),
        &std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    );
    crate::session_store::create_session(path, kind, &header).map_err(anyhow::Error::msg)
}

/// Persist the display name to the session's files.
///
/// `/resume` reads the name back from the SQLite `sessions.metadata`, so
/// naming a session that has no database yet also materialises one
/// (header + name) — otherwise the name could not survive a resume.
pub(super) fn persist_session_name(
    options: &mut InteractiveOptions,
    name: &str,
) -> anyhow::Result<()> {
    if options.session_database.is_none() {
        if let Some(directory) = options.session_dir.clone() {
            let path = directory.join(crate::session_store::session_file_name(
                options.storage,
                &crate::session_store::iso_timestamp_now(),
                &options.session_id,
            ));
            write_new_session_file(&path, &options.session_id, options.storage)?;
            options.session_database = Some(path);
        }
    }
    if let Some(path) = options.session_database.clone() {
        // The name goes through the session store so both backends record it
        // where their own readers look: a `session_info` line for JSONL, the
        // `sessions.metadata` column for SQLite. Writing only one is how a
        // named session loses its name on the other backend.
        crate::session_store::set_session_name(&path, &options.session_id, name)
            .map_err(anyhow::Error::msg)?;
    }
    Ok(())
}

/// Set `/name <text>` and extension `pi.setSessionName`: normalize,
/// persist, then reflect the name in the status bar. Mirrors upstream
/// `handleNameCommand` (`interactive-mode.ts:6193`); the two callers share
/// it because the extension's setter is documented to do the same thing.
pub(super) async fn set_session_name(app: &mut App, options: &mut InteractiveOptions, raw: &str) {
    let name = normalize_session_name(raw);
    if name.is_empty() {
        app.info("usage: /name <name>".to_string());
        return;
    }
    // A session without a database yet but with a session directory is
    // materialised by `persist_session_name`; only a run with persistence
    // off has nowhere to write.
    if options.session_database.is_none() && options.session_dir.is_none() {
        app.info("session persistence is disabled — the name was not saved".to_string());
        return;
    }
    match persist_session_name(options, &name) {
        Ok(()) => {
            if name != raw.trim() {
                app.info(format!(
                    "Session name was normalized from {raw:?} to {name:?}"
                ));
            }
            options.session_name = Some(name.clone());
            app.set_session_name(Some(name.clone()));
            // Upstream `session_info_changed`.
            deliver_extension_event(
                options.extensions.as_ref(),
                ExtensionEvent::SessionInfoChanged {
                    name: Some(name.clone()),
                },
            )
            .await;
            app.info(format!("Session name set: {name}"));
        }
        Err(err) => app.info(format!("could not save the session name: {err}")),
    }
}

/// Collapse runs of CR/LF into a single space and trim, matching
/// upstream `appendSessionInfo` (`session-manager.ts:1151`).
pub fn normalize_session_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_newline_run = false;
    for ch in raw.chars() {
        if ch == '\r' || ch == '\n' {
            if !in_newline_run {
                out.push(' ');
                in_newline_run = true;
            }
        } else {
            out.push(ch);
            in_newline_run = false;
        }
    }
    out.trim().to_string()
}

/// Apply `--name <text>` at startup: normalize, persist, and record the
/// name on the options so the status bar shows it. Returns the accepted
/// name, or `None` when the name is empty or session persistence is
/// disabled — the same two cases `/name` refuses.
///
/// A fresh interactive run hands the loop a database path whose file does
/// not exist yet (`TranscriptStore::open` stamps the header later), so the
/// header is written here first: `persist_session_name` needs a `sessions`
/// row to write the name into, exactly as `/name` does when it materialises
/// a database for a session that has none.
pub fn apply_cli_session_name(options: &mut InteractiveOptions, raw: &str) -> Option<String> {
    let name = normalize_session_name(raw);
    if name.is_empty() {
        return None;
    }
    if options.session_database.is_none() && options.session_dir.is_none() {
        return None;
    }
    if let Some(path) = options.session_database.clone() {
        if !path.exists()
            && write_new_session_file(&path, &options.session_id, options.storage).is_err()
        {
            return None;
        }
    }
    if persist_session_name(options, &name).is_err() {
        return None;
    }
    options.session_name = Some(name.clone());
    Some(name)
}

/// Flatten the text blocks of a content list into one string.
pub fn content_text(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            Content::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Render a stored entry as a message-view item, skipping entries that
/// have no place in the transcript (headers, extension bookkeeping,
/// compaction checkpoints).
pub(super) fn entry_to_item(entry: &SessionEntry) -> Option<MessageItem> {
    match entry {
        SessionEntry::UserMessage(message) => {
            Some(MessageItem::user(content_text(&message.content)))
        }
        SessionEntry::AssistantMessage(message) => {
            let mut item = MessageItem::assistant(content_text(&message.content));
            // Persisted thinking renders in the same block the live
            // `ThinkingDelta` stream fills.
            item.thinking = message
                .content
                .iter()
                .filter_map(|block| match block {
                    Content::Thinking(thinking) if !thinking.redacted => {
                        Some(thinking.thinking.as_str())
                    }
                    _ => None,
                })
                .filter(|text| !text.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            Some(item)
        }
        SessionEntry::ToolResult(result) => Some(MessageItem::tool(content_text(
            std::slice::from_ref(&*result.content),
        ))),
        // A recorded `!cmd` run renders as its command and output.
        SessionEntry::Extension { .. } if BashExecutionMessage::from_entry(entry).is_some() => {
            let bash = BashExecutionMessage::from_entry(entry)?;
            let mut text = format!("$ {}", bash.command);
            if !bash.output.is_empty() {
                text.push('\n');
                text.push_str(&bash.output);
            }
            if bash.cancelled {
                text.push_str("\n(cancelled)");
            } else if let Some(code) = bash.exit_code.filter(|code| *code != 0) {
                text.push_str(&format!("\n(exit {code})"));
            }
            Some(MessageItem::tool(text))
        }
        // A `/tree` branch summary renders under upstream's `[branch]` chrome.
        SessionEntry::Extension { .. } => crate::compaction::branch_summary::entry_summary(entry)
            .map(|summary| MessageItem {
                role: pi_tui::message::Role::BranchSummary,
                text: summary.to_string(),
                ..MessageItem::user("")
            }),
        _ => None,
    }
}
