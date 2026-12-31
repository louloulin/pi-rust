//! The interactive side of the session-level `pi.*` surface.
//!
//! What this file is for
//! ---------------------
//!
//! [`pi_extensions::session_state::SessionStateHost`] is the port; this is
//! the adapter an interactive session injects into it. It exists because the
//! state those methods report — the tool allowlist, the thinking level, the
//! slash commands, the session name, the turn in flight — belongs to a live
//! session on another thread, while the extension host runs on the JavaScript
//! thread under a mostly-synchronous contract.
//!
//! The split, and why it is two directions
//! ---------------------------------------
//!
//! * **Reads** come from a published [`SessionSnapshot`]. `pi.getActiveTools`
//!   has to answer inside a plain expression, so the value has to already be
//!   somewhere it can read; the loop republishes whenever the session's
//!   value moves, and a getter is then a lock and a clone.
//! * **Writes** are queued on a channel the loop drains, exactly like the
//!   `ctx.ui` region mutations in `ui_bridge.rs`. The loop is the only thing
//!   that can move the real state, and it does it between frames.
//!
//! Why the writes do not report success
//! ------------------------------------
//!
//! Upstream's `setActiveTools` and `setThinkingLevel` are `void`
//! (`types.ts:1406,1426`) — there is no channel to report through, and
//! `setActiveToolsByName` never fails in the first place. Making them
//! `async` here would buy an error an extension has no way to act on and
//! would diverge from the signature extensions were written against. So a
//! mutation is applied optimistically into the published snapshot and
//! queued; if the session turns out to disagree, the loop's next publish is
//! the correction. `setModel` is the exception because upstream's *is* a
//! promise (`types.ts:1419`) and its boolean is load-bearing.
//!
//! Read-after-write
//! ----------------
//!
//! Upstream is single-threaded, so `pi.setActiveTools(xs); pi.getActiveTools()`
//! agrees within one expression. Here the real apply is a frame away, so a
//! naive bridge would answer the getter from the pre-write snapshot. Every
//! mutator therefore publishes its new value into the snapshot **before**
//! returning — that is what makes the eleven installed packages that
//! narrow-then-check work at all.
//!
//! The turn in flight is the exception to the snapshot split
//! --------------------------------------------------------
//!
//! `ctx.abort()`, `ctx.hasPendingMessages()` and `ctx.waitForIdle()` all read
//! the turn the *frame loop* is running, and none of them can be answered
//! from a published snapshot:
//!
//! * `abort` has to cancel the token the turn's provider call already holds,
//!   and the cancellation has to be visible to the very next statement — the
//!   [`TurnState`] handle is the same object Esc cancels, fired in place.
//! * `waitForIdle` has to *sleep*, and `pi-llmgates-provider` bounds that
//!   sleep at 120 s (`dist/endpoint.js:73`), so it cannot be a poll.
//! * `hasPendingMessages` is asked from inside a `context` handler, which runs
//!   *during* the turn, so its answer moves between two snapshot publishes.
//!
//! The first two are handled by handing this adapter the loop's
//! [`TurnState`]; the third by a counter the loop refreshes every tick. Both
//! are installed lazily, because the loop builds its `App` after the extension
//! host is already running.
//!
//! Deliberately not here
//! ----------------------
//!
//! The TUI region surface lives in `ui_bridge.rs` and the frame loop is
//! shared. This bridge keeps its own channel so a session mutation does not
//! queue behind a component re-render, and so its tests need no terminal.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use pi_extensions::session_state::{
    ModelInfo, SessionInfo, SessionSnapshot, SessionStateHost, SystemPromptContextFile,
    SystemPromptOptionsInfo, SystemPromptSkill,
};
use pi_tui::app::TurnState;

use crate::session_transcript::{
    transcript_entry, transcript_tree, TranscriptProjection, TranscriptStore,
};
use tokio::sync::mpsc;

/// Project a live [`pi_protocol::Model`] onto the wire shape `ctx.model`
/// exposes.
///
/// The conversion lives here rather than in the frame loop so it can be
/// unit-tested without a terminal, and so there is exactly one place that
/// knows `pi_protocol::Model`'s field names are *not* the wire names. The
/// two that are easy to get wrong: `context_window` must cross as
/// `contextWindow`, and `Api`'s `Serialize` impl would emit
/// `anthropic_messages` where upstream's union says `anthropic-messages` —
/// [`pi_protocol::Api::api_id`] is the only correct source for that value.
pub fn model_info(model: &pi_protocol::Model) -> ModelInfo {
    ModelInfo {
        provider: model.provider.0.clone(),
        id: model.id.clone(),
        api: model.api.api_id().to_string(),
        label: model.label.clone(),
        context_window: model.context_window,
        max_tokens: model.max_output_tokens,
    }
}

/// Project the session's scalar identity onto the wire shape
/// `ctx.sessionManager` exposes.
///
/// The entry-tree half of upstream's `ReadonlySessionManager` is not
/// projected here: this build writes entries straight to SQLite and keeps
/// no in-memory list, so there is nothing to walk. The shim raises a named
/// gap error for those eight methods rather than answering `[]`.
/// `cwd` is a `&str` rather than a `&Path` because the driver already holds
/// it: `App::set_status_cwd` received it at startup for the footer's
/// location row, so the snapshot can read the same value back instead of
/// paying a `current_dir()` syscall on every publish.
pub fn session_info(
    session_id: &str,
    database: Option<&std::path::Path>,
    session_name: Option<&str>,
    cwd: Option<&str>,
) -> SessionInfo {
    SessionInfo {
        session_id: session_id.to_string(),
        session_file: database.map(|path| path.display().to_string()),
        session_dir: database
            .and_then(std::path::Path::parent)
            .map(|dir| dir.display().to_string()),
        session_name: session_name.map(str::to_string),
        cwd: cwd.map(str::to_string),
        // The scalar half cannot know the leaf or the entry tree: those
        // live in `TranscriptStore`, which the caller projects on top with
        // `with_transcript` below. `undefined` is upstream's answer on a
        // session with no entries, and the shim keeps it distinct from an
        // empty string.
        leaf_id: None,
        ..SessionInfo::default()
    }
}

/// Fill the entry-tree half of a [`SessionInfo`] from a live mirror.
///
/// A free function rather than a method on the wire type because
/// `SessionInfo` belongs to `pi-extensions` and the orphan rule forbids an
/// inherent impl here — and because the split is real: the scalars are the
/// session's identity and come from the driver, while the tree is the
/// mirror's. A caller that only has identity (a print-mode session, a test)
/// is not forced to build a tree it does not have.
pub fn with_transcript(
    mut info: SessionInfo,
    transcript: &TranscriptProjection<'_>,
) -> SessionInfo {
    info.leaf_id = transcript.leaf_id.map(str::to_string);
    info.header = transcript.header.map(transcript_entry);
    info.entries = transcript.entries.iter().map(transcript_entry).collect();
    info.branch = transcript
        .branch
        .iter()
        .map(|entry| transcript_entry(entry))
        .collect();
    info.context_entries = transcript
        .context_entries
        .iter()
        .map(|entry| transcript_entry(entry))
        .collect();
    info.tree = transcript
        .tree
        .iter()
        .map(|node| transcript_tree(node, transcript.labels))
        .collect();
    info
}

/// Project the options the system prompt was built from onto the wire shape
/// `ctx.getSystemPromptOptions()` returns.
///
/// A direct mapping, so the getter and the prompt the model received cannot
/// disagree. Any mode that knows its [`crate::system_prompt::SystemPromptOptions`]
/// publishes this in its snapshot; modes that do not get
/// [`derived_prompt_options`] instead of a thrown gap error.
pub fn system_prompt_options_info(
    native: &crate::system_prompt::SystemPromptOptions,
) -> SystemPromptOptionsInfo {
    SystemPromptOptionsInfo {
        custom_prompt: native.custom_prompt.clone(),
        selected_tools: native.selected_tools.clone(),
        tool_snippets: native.tool_snippets.clone(),
        prompt_guidelines: native.prompt_guidelines.clone(),
        append_system_prompt: native.append_system_prompt.clone(),
        // The prompt prints the directory with forward slashes, so the
        // getter reports the same spelling rather than a second one.
        cwd: native.cwd.to_string_lossy().replace('\\', "/"),
        context_files: native
            .context_files
            .iter()
            .map(|file| SystemPromptContextFile {
                path: file.path.to_string_lossy().into_owned(),
                content: file.content.clone(),
            })
            .collect(),
        skills: native
            .skills
            .iter()
            .map(|skill| SystemPromptSkill {
                name: skill.name.clone(),
                description: skill.description.clone(),
            })
            .collect(),
    }
}

/// Best-effort prompt options for a snapshot whose driver published none.
///
/// Derived from what the snapshot does know: the active tool list, each
/// tool's first description line and `promptGuidelines`, and the session cwd.
/// Context files and skills are unknown here and stay empty. This keeps
/// `ctx.getSystemPromptOptions()` answering (extensions such as
/// `prompt-customizer.ts` read `selectedTools` / `promptGuidelines`) instead
/// of throwing `ERR_PI_SDK_UNIMPLEMENTED`.
pub fn derived_prompt_options(snapshot: &SessionSnapshot) -> SystemPromptOptionsInfo {
    let mut guidelines: Vec<String> = Vec::new();
    let mut snippets = std::collections::BTreeMap::new();
    for name in &snapshot.active_tools {
        let Some(tool) = snapshot.all_tools.iter().find(|tool| &tool.name == name) else {
            continue;
        };
        if let Some(line) = tool.description.lines().next().filter(|l| !l.is_empty()) {
            snippets.insert(tool.name.clone(), line.to_string());
        }
        for guideline in tool.prompt_guidelines.iter().flatten() {
            if !guidelines.contains(guideline) {
                guidelines.push(guideline.clone());
            }
        }
    }
    SystemPromptOptionsInfo {
        selected_tools: snapshot.active_tools.clone(),
        tool_snippets: snippets,
        prompt_guidelines: guidelines,
        cwd: snapshot
            .session
            .as_ref()
            .and_then(|session| session.cwd.clone())
            .unwrap_or_else(|| ".".to_string()),
        ..SystemPromptOptionsInfo::default()
    }
}

/// A queued session mutation, drained by the interactive loop.
#[derive(Debug)]
pub enum SessionOp {
    /// Narrow the tool allowlist — `pi.setActiveTools(names)`.
    SetActiveTools(Vec<String>),
    /// Change the reasoning budget — `pi.setThinkingLevel(level)`.
    SetThinkingLevel(String),
    /// Switch model, answering the caller's promise.
    SetModel {
        /// The `Model` object the extension passed.
        model: serde_json::Value,
        /// Where the answer goes.
        reply: tokio::sync::oneshot::Sender<Result<bool, String>>,
    },
    /// `ctx.compact(options)` — summarize the context, answering through the
    /// caller's callbacks.
    Compact {
        /// Upstream's `CompactOptions.customInstructions` (`types.ts:298-302`),
        /// or `None` for a plain compaction.
        custom_instructions: Option<String>,
        /// Where the outcome goes; `Err` fires the caller's `onError`.
        reply: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    /// One of the ctx session replacements that needs the driver's own
    /// `App` — `newSession`, `switchSession`, `fork`, `navigateTree`.
    ///
    /// One variant rather than four because they share everything that
    /// matters here: a name the driver dispatches on, the caller's options
    /// bag, and an answer carrying upstream's `{cancelled: boolean}`. Four
    /// variants would be four copies of the same plumbing.
    SessionAction {
        /// The ctx method's name.
        op: String,
        /// Its argument object, as the shim received it.
        payload: serde_json::Value,
        /// Upstream resolves `{cancelled}`; `Err` is a rejection.
        reply: tokio::sync::oneshot::Sender<Result<serde_json::Value, String>>,
    },
}

/// The receiver half the interactive loop drains.
pub type SessionOpReceiver = mpsc::UnboundedReceiver<SessionOp>;

/// Both halves of one bridge, for whoever drives the session.
///
/// Grouped rather than passed as two arguments because they are one thing
/// split across a thread boundary: the state half goes into the extension
/// host, the mutation half comes back to the loop. Handing a caller the
/// state without the receiver would leave it able to publish values nothing
/// applies, and handing it the receiver without the state would leave the
/// publishes going somewhere the getters do not read.
pub struct SessionBridge {
    /// The port the extension host holds.
    pub state: Arc<TuiSessionState>,
    /// The mutations the loop drains.
    pub ops: SessionOpReceiver,
}

impl Default for SessionBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionBridge {
    /// Create both halves of a fresh bridge.
    pub fn new() -> Self {
        let (state, ops) = TuiSessionState::channel();
        Self { state, ops }
    }
    /// Take everything queued since the last frame, in request order.
    ///
    /// A separate method rather than one `drain(apply, snapshot)` because the
    /// caller is already in an async frame that holds `&mut App` and
    /// `&Agent`: folding the work into a closure would mean a future
    /// capturing those borrows, which `FnMut` cannot let escape. Taking the
    /// batch and publishing the result are two ordinary calls in the frame
    /// that already has the borrows, and the ordering guarantee moves to the
    /// call site, which is the only place that can see it anyway.
    ///
    /// Empty most frames; that is the common case, not a signal to skip the
    /// publish.
    pub fn take_batch(&mut self) -> Vec<SessionOp> {
        let mut batch = Vec::new();
        while let Ok(op) = self.ops.try_recv() {
            batch.push(op);
        }
        batch
    }

    /// Republish what the session holds after applying a batch.
    ///
    /// Always called, including on a frame that took an empty batch: this is
    /// the correction path for a narrowing the session refused, and skipping
    /// it would leave the extension reading back its own optimistic write
    /// until something else happened to move.
    pub fn publish(&self, snapshot: SessionSnapshot) {
        self.state.publish(snapshot);
    }
}

/// The [`SessionStateHost`] an interactive session injects.
///
/// Construction yields the receiver too, because the loop that owns the
/// session is the only thing that can apply a mutation and the only thing
/// that knows when the session's own values have moved.
pub struct TuiSessionState {
    /// The value the shim reads.
    ///
    /// Seeded rather than `None` so a getter before the first publish
    /// answers from the empty view: a session that has just started
    /// genuinely has no tools narrowed and no name.
    snapshot: Arc<Mutex<SessionSnapshot>>,
    tx: mpsc::UnboundedSender<SessionOp>,
    /// The session's entry mirror, installed by the loop once it has
    /// opened the database.
    ///
    /// `None` until then, and permanently `None` for a session with no
    /// database. `pi.setLabel` is the only reader: every other
    /// `ctx.sessionManager` method is answered from the published
    /// snapshot, because a getter cannot fail and a write can.
    transcript: Mutex<Option<Arc<Mutex<TranscriptStore>>>>,
    /// The turn the frame loop currently has in flight.
    ///
    /// A slot rather than a constructor argument because the loop builds its
    /// `App` — and therefore its [`TurnState`] — *after* the extension host
    /// is running: an extension may load, subscribe and call `isIdle()`
    /// before the first frame, which is the same startup ordering
    /// [`Self::install_transcript`] exists for.
    turn: OnceLock<Arc<TurnState>>,
    /// How many prompts are queued behind that turn.
    ///
    /// Refreshed by the loop on every tick, exactly like the busy flag the
    /// host reports through `host_is_idle`. An atomic rather than a
    /// [`SessionSnapshot`] field because nothing else reads it — the count is
    /// not part of upstream's snapshot shape, only `ctx.hasPendingMessages()`
    /// asks — and a whole-snapshot publish per frame for one `usize` would
    /// put the answer a frame out of date behind the optimistic writes that
    /// share that slot.
    pending: Arc<AtomicUsize>,
}

impl TuiSessionState {
    /// Build a bridge and the receiver the interactive loop drains.
    pub fn channel() -> (Arc<Self>, SessionOpReceiver) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Arc::new(Self {
                snapshot: Arc::new(Mutex::new(SessionSnapshot::default())),
                tx,
                transcript: Mutex::new(None),
                turn: OnceLock::new(),
                pending: Arc::new(AtomicUsize::new(0)),
            }),
            rx,
        )
    }

    /// The slot the interactive loop republishes into.
    ///
    /// Handed out rather than kept private so the loop can write the
    /// session's real values without holding this bridge, and so a reload
    /// that replaces the bridge does not have to re-plumb the reader.
    pub fn slot(&self) -> Arc<Mutex<SessionSnapshot>> {
        self.snapshot.clone()
    }

    /// Install the session's entry mirror.
    ///
    /// Separate from construction because the loop opens the database
    /// after the extension host is already running: an extension may load,
    /// subscribe and call `getSessionId()` before the mirror exists, and
    /// that ordering is a fact of startup, not something to design
    /// around.
    pub fn install_transcript(&self, store: Arc<Mutex<TranscriptStore>>) {
        *self.transcript.lock() = Some(store);
    }

    /// Install the loop's turn handle.
    ///
    /// Called every frame, because the loop has no one-time startup hook
    /// after its `App` exists; the first call records the handle and the rest
    /// are a branch on `OnceLock`. There is nothing to refresh — the handle is
    /// one allocation for the whole session, and [`TurnState`] reuses its
    /// token slot across turns.
    pub fn install_turn(&self, turn: Arc<TurnState>) {
        let _ = self.turn.set(turn);
    }

    /// Record how many prompts are queued behind the turn.
    ///
    /// Pushed by the loop next to the busy flag it reports to the host, so
    /// the two answers a `context` handler might compare (`isIdle()` and
    /// `hasPendingMessages()`) come from the same tick rather than from two
    /// moments a frame apart.
    pub fn set_pending(&self, pending: usize) {
        self.pending.store(pending, Ordering::SeqCst);
    }

    /// Republish the session's current values.
    ///
    /// The loop calls this whenever the session moves — a tool registers,
    /// the user narrows the allowlist, the level changes, a command is
    /// added. A whole snapshot rather than a delta keeps the reader a single
    /// clone, and it is the correction path for an optimistic write the
    /// session did not accept.
    pub fn publish(&self, snapshot: SessionSnapshot) {
        *self.snapshot.lock() = snapshot;
    }
}

impl std::fmt::Debug for TuiSessionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TuiSessionState").finish_non_exhaustive()
    }
}

#[async_trait::async_trait]
impl SessionStateHost for TuiSessionState {
    fn snapshot(&self) -> Option<SessionSnapshot> {
        let mut snapshot = self.snapshot.lock().clone();
        if snapshot.system_prompt_options.is_none() {
            snapshot.system_prompt_options = Some(derived_prompt_options(&snapshot));
        }
        Some(snapshot)
    }

    fn set_label(&self, entry_id: &str, label: Option<&str>) -> Result<(), String> {
        let store = self
            .transcript
            .lock()
            .clone()
            .ok_or_else(|| "this session has no entry tree to label".to_string())?;
        let mut store = store.lock();
        let result = store
            .append_label(entry_id, label)
            .map(|_| ())
            .map_err(|error| error.to_string());
        // Commit immediately rather than waiting for the frame loop: the
        // extension is told the label was set, and a label that is only in
        // the staging buffer is a label a crash loses.
        if result.is_ok() {
            if let Err(error) = store.commit() {
                return Err(error.to_string());
            }
        }
        result
    }

    fn set_active_tools(&self, names: Vec<String>) -> Result<(), String> {
        // Publish first, queue second. A caller that narrows and then reads
        // in the same expression gets the new list even though the session
        // has not applied it yet; the loop's next publish is the truth.
        self.snapshot.lock().active_tools = names.clone();
        self.tx
            .send(SessionOp::SetActiveTools(names))
            .map_err(|_| "the interactive session is gone".to_string())
    }

    fn set_thinking_level(&self, level: String) -> Result<(), String> {
        self.snapshot.lock().thinking_level = level.clone();
        self.tx
            .send(SessionOp::SetThinkingLevel(level))
            .map_err(|_| "the interactive session is gone".to_string())
    }

    async fn set_model(&self, model: serde_json::Value) -> Result<bool, String> {
        // Not optimistic: no getter reports the model back, so there is
        // nothing to keep consistent — and this one *can* fail, so the
        // caller gets the real answer rather than a queued guess.
        let (reply, wait) = tokio::sync::oneshot::channel();
        self.tx
            .send(SessionOp::SetModel { model, reply })
            .map_err(|_| "the interactive session is gone".to_string())?;
        wait.await
            .map_err(|_| "the interactive session dropped the request".to_string())?
    }

    fn abort(&self) -> Result<(), String> {
        // Queued nowhere: `TurnState::fire` cancels the token the running
        // turn's provider call already holds, so the cancellation is in place
        // before this returns. That is the whole contract — upstream's
        // `pi-background-tasks` guard calls this from a `context` handler to
        // stop the provider call that handler precedes, and its comment
        // records that a *throw* from that same handler does not stop
        // dispatch, so a deferred cancel would let the request out first.
        self.turn
            .get()
            .ok_or_else(|| "this session has no running turn to interrupt".to_string())?
            .fire();
        Ok(())
    }

    fn has_pending_messages(&self) -> bool {
        self.pending.load(Ordering::SeqCst) > 0
    }

    async fn wait_for_idle(&self) -> Result<(), String> {
        // Awaits the turn's own flag rather than polling it. The wait can last
        // minutes — `pi-llmgates-provider` runs `/endpoint-setting` behind a
        // 120 s bound (`dist/endpoint.js:73`) — and a poll would burn a core
        // for that whole stretch while the command handler sits on the frame
        // loop's `execute_command`, which is exactly why the flag has a
        // versioned wakeup rather than being a bare atomic.
        //
        // No installed turn means the frame loop has not started one, so the
        // agent is idle by definition (an extension can call this while it
        // loads, before the first frame): resolve instead of rejecting.
        if let Some(turn) = self.turn.get() {
            turn.wait_until_idle().await;
        }
        Ok(())
    }

    async fn session_action(
        &self,
        op: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        // Every arm here is "queue it, let the loop answer". The loop owns
        // the session — the `App`, the agent and the session store — so an
        // action cannot be carried out here; it can only be asked for. The
        // oneshot is what turns "asked" into "done", and the caller is
        // blocked on it exactly as long as the answer takes.
        //
        // `ctx.compact()` is the member that works from an *event* handler
        // (upstream publishes it on `ExtensionContext`, `types.ts:346`):
        // those handlers run on the agent's event pump, so awaiting the loop
        // is fine and the caller's `onComplete` / `onError` fire from the
        // reply. The five session replacements below are command-ctx members
        // and a command handler runs *from* the loop, which is awaiting this
        // promise — so they are refused with a reason rather than deadlocking
        // the driver until the call deadline fires. They become answerable
        // when command dispatch moves off the frame loop.
        match op {
            "compact" => {
                let instructions = payload
                    .get("customInstructions")
                    .and_then(|value| value.as_str())
                    .map(str::to_string);
                let (reply, wait) = tokio::sync::oneshot::channel();
                self.tx
                    .send(SessionOp::Compact {
                        custom_instructions: instructions,
                        reply,
                    })
                    .map_err(|_| "the interactive session is gone".to_string())?;
                match wait.await {
                    Ok(Ok(())) => Ok(serde_json::Value::Null),
                    Ok(Err(message)) => Err(message),
                    // The loop dropped the answer without replying, which it
                    // does when the session ends mid-request.
                    Err(_) => Err("the session ended before it answered".to_string()),
                }
            }
            // The four the driver can carry out. A command handler runs
            // from the frame loop, so this queues the request and waits —
            // which is only safe because the loop *starts* commands instead
            // of awaiting them (`command_dispatch::run_slash_command`).
            "newSession" | "switchSession" | "fork" | "navigateTree" | "reload" => {
                let (reply, wait) = tokio::sync::oneshot::channel();
                self.tx
                    .send(SessionOp::SessionAction {
                        op: op.to_string(),
                        payload,
                        reply,
                    })
                    .map_err(|_| "the interactive session is gone".to_string())?;
                match wait.await {
                    Ok(answer) => answer,
                    Err(_) => Err("the session ended before it answered".to_string()),
                }
            }
            other => Err(format!("ctx.{other}() is not a session action")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bridge() -> (Arc<TuiSessionState>, SessionOpReceiver) {
        TuiSessionState::channel()
    }

    #[test]
    fn a_getter_before_any_publish_answers_the_empty_view() {
        let (state, _rx) = bridge();
        let snapshot = state.snapshot().expect("always published");
        assert!(snapshot.active_tools.is_empty());
        assert!(snapshot.all_tools.is_empty());
        assert!(snapshot.commands.is_empty());
        assert!(snapshot.session_name.is_none());
    }

    #[test]
    fn a_narrowed_allowlist_is_visible_before_the_loop_drains() {
        // The point of the optimistic write. Upstream is single-threaded, so
        // `setActiveTools(xs); getActiveTools()` agrees; here the apply is a
        // frame away, and without this the eleven packages that
        // narrow-then-check would read the previous turn's list.
        let (state, mut rx) = bridge();
        state
            .set_active_tools(vec!["bash".to_string(), "read".to_string()])
            .expect("queue");
        assert_eq!(
            state.snapshot().expect("published").active_tools,
            ["bash", "read"]
        );
        assert!(matches!(
            rx.try_recv().expect("queued"),
            SessionOp::SetActiveTools(names) if names == ["bash", "read"]
        ));
    }

    #[test]
    fn a_narrowing_reaches_the_loop_in_the_caller_s_order() {
        let (state, mut rx) = bridge();
        state
            .set_active_tools(vec!["grep".to_string(), "bash".to_string()])
            .expect("queue");
        match rx.try_recv().expect("queued") {
            SessionOp::SetActiveTools(names) => assert_eq!(names, ["grep", "bash"]),
            other => panic!("expected a narrowing, got {other:?}"),
        }
    }

    #[test]
    fn the_new_level_replaces_the_old_one() {
        let (state, mut rx) = bridge();
        state.publish(SessionSnapshot {
            thinking_level: "low".to_string(),
            ..SessionSnapshot::default()
        });
        state
            .set_thinking_level("xhigh".to_string())
            .expect("queue");
        assert_eq!(state.snapshot().expect("published").thinking_level, "xhigh");
        assert!(matches!(
            rx.try_recv().expect("queued"),
            SessionOp::SetThinkingLevel(level) if level == "xhigh"
        ));
    }

    #[test]
    fn a_mutation_after_the_loop_is_gone_is_refused_rather_than_queued_forever() {
        // A dropped receiver means the session ended. Reporting that beats
        // a `send` that succeeds into a channel nobody drains and a getter
        // that reports a change the session never made.
        let (state, rx) = bridge();
        drop(rx);
        assert!(state.set_active_tools(vec!["bash".to_string()]).is_err());
        assert!(state.set_thinking_level("high".to_string()).is_err());
    }

    #[tokio::test]
    async fn set_model_answers_with_the_loop_s_boolean() {
        // `false` is upstream's "provider not authenticated"
        // (`agent-session.ts:2637-2641`); a host that declines is an `Err`.
        // Collapsing them would make `if (await pi.setModel(m))` pass on a
        // host that never tried.
        let (state, mut rx) = bridge();
        let waiting = tokio::spawn({
            let state = state.clone();
            async move { state.set_model(serde_json::json!({"id": "m"})).await }
        });
        match rx.recv().await.expect("queued") {
            SessionOp::SetModel { reply, .. } => {
                reply.send(Ok(false)).expect("answer");
            }
            other => panic!("expected a model switch, got {other:?}"),
        }
        assert!(!waiting.await.expect("joined").expect("answered"));
    }

    #[tokio::test]
    async fn a_model_request_the_loop_drops_rejects_rather_than_hanging() {
        // A promise that never settles is the worst failure an extension can
        // see: `await pi.setModel(m)` would wedge whatever awaited it with
        // no error to catch.
        let (state, mut rx) = bridge();
        let waiting = tokio::spawn({
            let state = state.clone();
            async move { state.set_model(serde_json::json!({"id": "m"})).await }
        });
        drop(rx.recv().await.expect("queued"));
        assert!(waiting.await.expect("joined").is_err());
    }

    fn armed(busy: bool) -> (Arc<TuiSessionState>, Arc<TurnState>) {
        let (state, _rx) = bridge();
        let turn = Arc::new(TurnState::new());
        turn.set_busy_for_test(busy);
        state.install_turn(turn.clone());
        (state, turn)
    }

    #[test]
    fn abort_before_the_loop_installs_a_turn_is_refused() {
        // The adapter exists before the `App` does — `main.rs` injects the
        // state half into the host and only then builds the driver — so a
        // `context` handler can run with no turn handle installed. `Err` is
        // the truthful answer, and it stays a *throw* in the shim rather than
        // a silent `undefined`, because a swallowed refusal is
        // indistinguishable from a guard that held.
        let (state, _rx) = bridge();
        assert!(state.abort().is_err());
    }

    #[test]
    fn abort_fires_the_running_turn_s_own_token() {
        // The barrier. `pi-background-tasks`' child guard calls `abort()`
        // from a `context` handler to stop the provider call that handler
        // precedes, so the cancel has to be in place before the call
        // returns — not queued for the loop's next frame.
        let (state, turn) = armed(true);
        let token = tokio_util::sync::CancellationToken::new();
        turn.begin(token.clone());
        assert!(!token.is_cancelled(), "nothing has aborted yet");

        state.abort().expect("a turn was in flight");
        assert!(
            token.is_cancelled(),
            "ctx.abort() must cancel the turn's own token, not a fresh one"
        );
    }

    #[test]
    fn a_turn_stays_running_after_its_own_abort() {
        // `waitForIdle` after `abort` has to mean "the turn actually
        // stopped", not "my abort was recorded": the pair is the documented
        // way to make sure a request is out of the way, and a turn reported
        // finished the instant it was asked to stop would let the caller
        // proceed underneath a provider call still in flight.
        let (state, turn) = armed(true);
        turn.begin(tokio_util::sync::CancellationToken::new());
        state.abort().expect("a turn was in flight");
        assert!(
            turn.is_running(),
            "the turn is not over until its task says so"
        );
    }

    #[test]
    fn an_abort_with_no_turn_in_flight_still_succeeds() {
        // Upstream returns `void`: there is no channel to report through, and
        // a session sitting idle has nothing to interrupt. Refusing here
        // would make a plugin's `finally`-style abort raise on the common
        // path — a run that already finished.
        let (state, _turn) = armed(false);
        assert!(state.abort().is_ok());
    }

    #[test]
    fn has_pending_messages_follows_the_loop_s_tick() {
        let (state, _rx) = bridge();
        assert!(
            !state.has_pending_messages(),
            "a session nothing has queued behind is not a guess, it is the answer"
        );
        state.set_pending(2);
        assert!(state.has_pending_messages());
        // The loop publishes the depth, not a latch: the queue drains as the
        // turn consumes it, and a sticky `true` would make every later
        // `hasPendingMessages()` wrong.
        state.set_pending(0);
        assert!(!state.has_pending_messages());
    }

    #[tokio::test]
    async fn wait_for_idle_before_the_loop_installs_a_turn_resolves() {
        // No installed turn means no turn has started: the agent is idle, so
        // an extension waiting during load must not be rejected.
        let (state, _rx) = bridge();
        assert!(state.wait_for_idle().await.is_ok());
    }

    #[test]
    fn a_snapshot_without_prompt_options_gets_derived_ones() {
        let (state, _rx) = bridge();
        state.publish(SessionSnapshot {
            active_tools: vec!["read".to_string()],
            ..SessionSnapshot::default()
        });
        let options = state
            .snapshot()
            .and_then(|snapshot| snapshot.system_prompt_options)
            .expect("derived options are always present");
        assert_eq!(options.selected_tools, ["read"]);
    }

    #[tokio::test]
    async fn wait_for_idle_returns_at_once_when_no_turn_is_running() {
        let (state, _turn) = armed(false);
        tokio::time::timeout(std::time::Duration::from_secs(1), state.wait_for_idle())
            .await
            .expect("an idle session must not make the caller wait for a change")
            .expect("idle is a real answer, not a refusal");
    }

    #[tokio::test]
    async fn wait_for_idle_resolves_when_the_turn_s_task_returns() {
        // The 120 s wait `pi-llmgates-provider` puts behind `/endpoint`
        // (`dist/endpoint.js:73`). It has to settle on the turn's own signal
        // rather than on a frame: a command handler runs *from* the loop, so
        // the loop cannot tick while one is waiting.
        let (state, turn) = armed(true);
        let waiting = tokio::spawn({
            let state = state.clone();
            async move { state.wait_for_idle().await }
        });
        tokio::spawn({
            let turn = turn.clone();
            async move {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                turn.end();
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(10), waiting)
            .await
            .expect("the wait must end when the turn does")
            .expect("joined")
            .expect("the host waited");
    }

    #[tokio::test]
    async fn a_wait_started_after_the_turn_ended_does_not_hang() {
        // The lost-wakeup case. `end()` runs between the waiter's read of the
        // flag and its registration; a bare notification would be missed and
        // the caller would wait for a *second* turn that never comes. The
        // flag is versioned, so the change is seen either way.
        let (state, turn) = armed(true);
        turn.end();
        tokio::time::timeout(std::time::Duration::from_secs(1), state.wait_for_idle())
            .await
            .expect("a change that already happened must not be waited for")
            .expect("the turn had ended");
    }

    #[test]
    fn publishing_replaces_the_whole_view() {
        // The loop publishes a whole snapshot rather than a delta, so a
        // value that moved *out* of the session — a command removed, a tool
        // unregistered — has to disappear rather than linger. This is also
        // the correction path for an optimistic write the session refused.
        let (state, _rx) = bridge();
        state.publish(SessionSnapshot {
            session_name: Some("first".to_string()),
            ..SessionSnapshot::default()
        });
        state.publish(SessionSnapshot::default());
        assert!(state.snapshot().expect("published").session_name.is_none());
    }

    #[test]
    fn drain_applies_everything_queued_and_then_republishes() {
        let (state, ops) = TuiSessionState::channel();
        let mut bridge = SessionBridge {
            state: state.clone(),
            ops,
        };
        state
            .set_active_tools(vec!["read".to_string()])
            .expect("queue");
        state.set_thinking_level("high".to_string()).expect("queue");

        let applied = std::sync::Arc::new(Mutex::new(Vec::new()));
        let recorder = applied.clone();
        let batch = bridge.take_batch();
        assert_eq!(batch.len(), 2, "both mutations arrive in one batch");
        for op in &batch {
            let label = match op {
                SessionOp::SetActiveTools(names) => format!("tools:{names:?}"),
                SessionOp::SetThinkingLevel(level) => format!("level:{level}"),
                SessionOp::SetModel { .. } => "model".to_string(),
                SessionOp::Compact { .. } => "compact".to_string(),
                SessionOp::SessionAction { .. } => "session-action".to_string(),
            };
            recorder.lock().push(label);
        }
        bridge.publish(SessionSnapshot::default());

        assert_eq!(
            *applied.lock(),
            ["tools:[\"read\"]", "level:high"],
            "every queued mutation is applied, in order"
        );
        assert!(
            bridge.take_batch().is_empty(),
            "the batch is taken once; the next frame starts empty"
        );
    }

    /// The five command-ctx session replacements refuse with a reason, not
    /// with an `undefined` answer: an extension that awaits
    /// `ctx.switchSession()` and reads `cancelled` must not be told the user
    /// backed out of a switch that never had a chance to happen.
    ///
    /// `compact` is deliberately *not* in the list — it is an event-ctx
    /// member and has a real implementation. This pins its other end: with
    /// no loop on the far side of the channel it reports the session as
    /// gone rather than hanging.
    #[test]
    fn session_actions_refuse_with_a_reason_and_compact_reports_a_lost_session() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let (state, ops) = TuiSessionState::channel();
            // An op the driver does not know must refuse — naming itself, so
            // the author knows which call did not happen. (`reload` is wired
            // through the loop like the four session replacements.)
            let outcome = state
                .session_action("teleport", serde_json::json!({}))
                .await;
            let message = outcome.expect_err("an unknown action must not resolve");
            assert!(
                message.contains("teleport"),
                "the refusal must name the member it refused: {message}"
            );

            // `compact` is the one that is wired: dropping the receiver is
            // what a session that has gone away looks like.
            drop(ops);
            let outcome = state.session_action("compact", serde_json::json!({})).await;
            let message = outcome.expect_err("a lost session cannot compact");
            assert!(
                message.contains("gone"),
                "a lost session must be reported, not hang: {message}"
            );

            // `contextUsage` is the read that does work, and an unpublished
            // snapshot answers `None` — upstream's "not known yet", never a
            // zero.
            assert!(state.context_usage().is_none());
        });
    }

    /// `ctx.compact()` really reaches the loop, instructions and all, and
    /// the extension's promise is answered from the loop's own result.
    #[test]
    fn compact_queues_the_request_and_is_answered_from_the_loop() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let (state, mut ops) = TuiSessionState::channel();
            let caller = tokio::spawn(async move {
                state
                    .session_action(
                        "compact",
                        serde_json::json!({ "customInstructions": "只保留结论" }),
                    )
                    .await
            });
            // The send happens on the first poll, so one yield is enough for
            // the request to be observable on the loop's side.
            tokio::task::yield_now().await;
            let op = ops.try_recv().expect("the compact request must be queued");
            match op {
                SessionOp::Compact {
                    custom_instructions,
                    reply,
                } => {
                    assert_eq!(custom_instructions.as_deref(), Some("只保留结论"));
                    // Upstream's `compact` resolves `undefined`, which is
                    // what the shim forwards to `onComplete`.
                    reply.send(Ok(())).expect("answer the caller");
                }
                other => panic!("expected a compact op, got {other:?}"),
            }
            let answered = caller.await.expect("caller task");
            assert_eq!(answered.expect("accepted"), serde_json::Value::Null);
        });
    }

    #[test]
    fn drain_republishes_over_an_optimistic_write_the_session_refused() {
        // The bridge publishes a request the moment it is made, so a
        // narrowing the session turns out to refuse would otherwise be read
        // back by the extension until something else moved. The republish
        // at the end of the drain is the correction.
        let (state, ops) = TuiSessionState::channel();
        let mut bridge = SessionBridge {
            state: state.clone(),
            ops,
        };
        state
            .set_active_tools(vec!["bash".to_string()])
            .expect("queue");
        assert_eq!(bridge.state.snapshot().expect("p").active_tools, ["bash"]);

        // The loop takes the request and declines it — the name is not in the
        // session's registry — then republishes what it actually holds.
        assert_eq!(
            bridge.take_batch().len(),
            1,
            "the request reaches the loop, which is what refuses it"
        );
        bridge.publish(SessionSnapshot::default());
        assert!(
            bridge.state.snapshot().expect("p").active_tools.is_empty(),
            "the session's own value wins over the optimistic one"
        );
    }

    #[test]
    fn the_bridge_and_the_loop_share_one_slot() {
        // The reader the shim uses and the writer the loop uses are the same
        // allocation; a bridge that handed out a copy would let a publish
        // land somewhere the getter does not read.
        let (state, _rx) = bridge();
        state.slot().lock().session_name = Some("shared".to_string());
        assert_eq!(
            state.snapshot().expect("published").session_name,
            Some("shared".to_string())
        );
    }

    fn sample_model() -> pi_protocol::Model {
        pi_protocol::Model {
            provider: pi_protocol::ProviderId::new("anthropic"),
            id: "claude-haiku-4-5".to_string(),
            api: pi_protocol::Api::AnthropicMessages,
            label: Some("Haiku 4.5".to_string()),
            context_window: 200_000,
            max_output_tokens: 8_192,
        }
    }

    #[test]
    fn model_info_uses_the_extension_wire_spelling() {
        // The two fields whose serde spelling is wrong for an extension:
        // `context_window` must cross as `contextWindow`, and `Api`'s own
        // `Serialize` impl would emit `anthropic_messages` where upstream's
        // `Api` union says `anthropic-messages`.
        let info = model_info(&sample_model());
        assert_eq!(info.api, "anthropic-messages");
        assert_eq!(info.context_window, 200_000);
        assert_eq!(info.max_tokens, 8_192);

        let json = serde_json::to_value(&info).expect("serialize model info");
        assert_eq!(json["contextWindow"], 200_000);
        assert_eq!(json["maxTokens"], 8_192);
        assert_eq!(json["api"], "anthropic-messages");
        assert!(json.get("context_window").is_none());
        assert!(json.get("max_output_tokens").is_none());
    }

    #[test]
    fn model_info_round_trips_through_every_api_id() {
        // `Api::api_id` is the single source of truth for the wire value.
        // If it ever drifts from the ids the shim hands the compat bridge,
        // an extension branching on `ctx.model.api` takes the wrong arm —
        // so pin every variant rather than the one this test happens to use.
        for api in [
            pi_protocol::Api::AnthropicMessages,
            pi_protocol::Api::OpenAiResponses,
            pi_protocol::Api::OpenAiChatCompletions,
            pi_protocol::Api::GoogleGenerativeAi,
            pi_protocol::Api::AzureOpenAiResponses,
            pi_protocol::Api::BedrockConverse,
            pi_protocol::Api::CohereV2,
            pi_protocol::Api::MistralConversations,
            pi_protocol::Api::Faux,
        ] {
            let model = pi_protocol::Model {
                api,
                ..sample_model()
            };
            let info = model_info(&model);
            assert_eq!(info.api, api.api_id());
            assert_eq!(
                pi_protocol::Api::from_api_id(&info.api),
                Some(api),
                "{api:?} must round-trip through the wire id"
            );
        }
    }

    #[test]
    fn session_info_derives_the_directory_and_keeps_absences_absent() {
        let info = session_info(
            "0199-session",
            Some(std::path::Path::new("/tmp/pi/sessions/demo.sqlite")),
            Some("demo run"),
            Some("/tmp/pi/project"),
        );
        assert_eq!(info.session_id, "0199-session");
        assert_eq!(
            info.session_file.as_deref(),
            Some("/tmp/pi/sessions/demo.sqlite")
        );
        assert_eq!(info.session_dir.as_deref(), Some("/tmp/pi/sessions"));
        assert_eq!(info.session_name.as_deref(), Some("demo run"));
        assert_eq!(info.cwd.as_deref(), Some("/tmp/pi/project"));
        // No entry-tree mirror means no leaf; `None` must stay absent from
        // the wire rather than becoming an empty string an extension would
        // branch on as if it were an id.
        assert!(info.leaf_id.is_none());
        let json = serde_json::to_value(&info).expect("serialize session info");
        assert!(json.get("leafId").is_none());
    }

    #[test]
    fn session_info_without_a_database_reports_nothing_rather_than_a_guess() {
        // A print-mode session has no file. Upstream's `getSessionFile()`
        // is `undefined` there, and an invented path would be worse than
        // the absence: an extension that stats it would conclude the
        // session is on disk when it is not.
        let info = session_info("0199-session", None, None, None);
        assert_eq!(info.session_id, "0199-session");
        assert!(info.session_file.is_none());
        assert!(info.session_dir.is_none());
        assert!(info.session_name.is_none());
        assert!(info.cwd.is_none());
    }
}
