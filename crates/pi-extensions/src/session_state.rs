//! The injection port behind `pi.getActiveTools` and its siblings.
//!
//! Why this is a port and not a field
//! -------------------------------
//!
//! The ten methods this module backs — `getActiveTools`, `setActiveTools`,
//! `getAllTools`, `getCommands`, `getSessionName`, `getThinkingLevel`,
//! `setThinkingLevel`, `setModel` — all read or write state that lives in
//! `pi-coding-agent`'s `AgentSession`, a type this crate cannot name:
//! `pi-coding-agent` depends on `pi-extensions`, so the dependency cannot be
//! inverted to reach it. The port therefore lives in the layer that needs it
//! and the crate that owns the session injects it through
//! [`crate::host::HostOptions::session_state`].
//!
//! This is the same shape as [`crate::host::UiRegionHost`] and
//! [`crate::sdk_toolkit::SdkToolkit`], and for the same reason. What makes
//! this one different is **synchronous contract**: every getter here returns
//! a plain value, not a `Promise`, because upstream's do not
//! (`types.ts:1398-1430` — `getActiveTools(): string[]`,
//! `getThinkingLevel(): ThinkingLevel`). An extension calls
//! `pi.getActiveTools()` inside a plain expression, so the answer has to be
//! there when the call returns. The implementor therefore keeps a snapshot
//! current on its own and these methods only read it; only
//! [`set_model`](SessionStateHost::set_model) is async, because upstream's
//! `setModel` genuinely returns `Promise<boolean>` (it fails when the
//! target provider is not authenticated, which takes a round trip).
//!
//! Why a snapshot and not a live read
//! ---------------------------------
//!
//! The alternative — locking the session on every getter — puts an
//! extension's property read on the critical path of an interactive turn.
//! The shim calls `getActiveTools()` from tool-availability checks that run
//! inside a render, so that is a per-frame lock on the wrong side of a
//! `Mutex`. The interactive adapter republishes the snapshot when the value
//! changes (a tool registers, the user narrows the allowlist, the level
//! moves), which is the same discipline [`crate::host::UiRegionHost`] uses
//! for [`environment`](crate::host::UiRegionHost::environment).
//!
//! Wire format is camelCase, and that is deliberate
//! ------------------------------------------------
//!
//! [`ToolInfo`], [`SlashCommandInfo`] and [`SourceInfo`] exist **only** to
//! cross this boundary, so their serialized form is upstream's own field
//! spelling (`promptGuidelines`, `sourceInfo`, `baseDir`) rather than Rust's.
//! The shim then forwards the JSON untouched, which is where the bugs would
//! otherwise be: a `rename_all = "camelCase"` the reader has to know about
//! is one more thing that can be forgotten, and a mistyped hand-written
//! mapper in the shim is a field that reads `undefined` in an extension
//! rather than a compile error. The Rust *field names* stay snake_case, so
//! nothing on this side of the bridge changes.
//!
//! [`SessionSnapshot`] is serialized the same way (`active_tools` becomes
//! `activeTools`) for consistency with its neighbours.
//!
//! The one asymmetry worth naming: `setActiveTools` and `setThinkingLevel`
//! are **void** upstream but the values they write are read back by a
//! getter. An implementation that queues the write and returns before the
//! snapshot updates makes `pi.setActiveTools(xs); pi.getActiveTools()`
//! disagree within one tick. Implementations should update the snapshot
//! before returning from the setter, and the async side is only for the
//! mutation's own side effects (events, persistence).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// One entry of `pi.getAllTools()` — upstream's `ToolInfo`
/// (`types.ts:1645`).
///
/// `ToolInfo` is a `Pick` of `ToolDefinition` plus a `sourceInfo`, so this
/// carries exactly those five fields. `label` is deliberately **absent**:
/// upstream's pick does not include it, and an extension that reached for
/// `info.label` upstream would have read `undefined`, so reproducing the
/// omission is the compatible answer rather than a gap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolInfo {
    /// Stable identifier the model invokes the tool by.
    pub name: String,
    /// Description shown to the model.
    pub description: String,
    /// JSON Schema for the tool's parameters object.
    pub parameters: serde_json::Value,
    /// Extra lines the extension wants appended to the system prompt.
    ///
    /// Upstream's `promptGuidelines` is `string[] | undefined`
    /// (`types.ts:1645` picks it off `ToolDefinition`); absent here means
    /// `undefined` rather than `[]` so a caller branching on
    /// `if (info.promptGuidelines)` behaves as it does upstream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_guidelines: Option<Vec<String>>,
    /// Where the tool came from — upstream's `sourceInfo`
    /// (`packages/coding-agent/src/core/source-info.ts:6`).
    pub source_info: SourceInfo,
}

impl ToolInfo {
    /// Whether this tool's `promptGuidelines` is set, for the shim's
    /// `guidelines.length` guard.
    ///
    /// The shim reads the field through serde so it never has to know the
    /// upstream spelling; this only exists so a Rust caller can ask the
    /// question without materialising the vec.
    pub fn has_guidelines(&self) -> bool {
        self.prompt_guidelines
            .as_ref()
            .is_some_and(|list| !list.is_empty())
    }
}

/// Where a tool or a slash command was declared — upstream's `SourceInfo`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInfo {
    /// The file the declaration came from.
    pub path: String,
    /// Which loader found it (`"builtin"`, a package name, …).
    pub source: String,
    /// Upstream's `SourceScope`.
    pub scope: String,
    /// Upstream's `SourceOrigin`.
    pub origin: String,
    /// Directory the resource was resolved against, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_dir: Option<String>,
}

/// One entry of `pi.getCommands()` — upstream's `SlashCommandInfo`
/// (`packages/coding-agent/src/core/slash-commands.ts:6`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlashCommandInfo {
    /// The command name, without the leading slash.
    pub name: String,
    /// Help text. Absent rather than empty so a caller branching on
    /// `cmd.description` sees upstream's `undefined`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Upstream's `SlashCommandSource` discriminator.
    pub source: String,
    /// Where the command was declared.
    pub source_info: SourceInfo,
}

/// `ctx.model` — upstream's `Model` (`packages/ai/src/types.ts:845`).
///
/// ## Why this is not `pi_protocol::Model`
///
/// Two independent reasons, both of which would show up inside an extension
/// as a silently wrong value rather than as a compile error:
///
/// 1. **Field spelling.** `pi_protocol::Model` serialises with serde's
///    default `snake_case`, so `context_window` crosses as
///    `context_window`. Upstream reads `ctx.model.contextWindow`, and
///    `undefined` is what an extension would get. Same for `max_output_tokens`
///    against upstream's `maxTokens`.
/// 2. **The `api` value.** `Api`'s `Serialize` impl emits
///    `anthropic_messages`; upstream's `Api` union is `"anthropic-messages"`
///    (`packages/ai/src/types.ts:17-27`). An extension branching on
///    `ctx.model.api === "anthropic-messages"` would take the wrong arm.
///    [`pi_protocol::Api::api_id`] is the authoritative mapping and is the
///    only thing allowed to produce the value written here.
///
/// The type is deliberately the *subset* pi-rust actually models. Upstream's
/// `Model` has fifteen fields; nine of them (`name`, `baseUrl`, `reasoning`,
/// `input`, `cost`, `thinkingLevelMap`, `samplingParams`, `headers`,
/// `compat`) have no counterpart in `pi_protocol::Model`. Publishing a
/// `null` for each would be a lie about data the host does not have, so they
/// are simply absent and an extension that reads one gets `undefined` — the
/// same thing it would get from a build that predates the field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    /// Upstream `provider`.
    pub provider: String,
    /// Upstream `id`.
    pub id: String,
    /// Upstream `api`, in the wire spelling (`anthropic-messages`).
    pub api: String,
    /// Upstream `name`. Absent rather than empty so a caller branching on
    /// `ctx.model.name` sees `undefined` instead of `""`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Upstream `contextWindow`.
    pub context_window: u32,
    /// Upstream `maxTokens`.
    pub max_tokens: u32,
}

/// One session entry, in the shape `ctx.sessionManager` reads it.
///
/// Upstream models an entry as a `SessionEntryBase` of exactly four
/// required fields (`type` / `id` / `parentId` / `timestamp`,
/// `session-manager.ts:46-51`) with each variant's own data spread
/// alongside them — a `message` entry carries `.message`, a `compaction`
/// entry carries `.summary` and `.retainedTail`. So the variant data is
/// [`flatten`](serde)ed rather than nested under a `data` key: an
/// extension reading `entry.message.role` has to find it there, and a
/// nested shape would answer `undefined` to every one of them.
///
/// `timestamp` crosses as an ISO 8601 string, not the row's integer
/// milliseconds, because that is what upstream stores in the file and what
/// `new Date(entry.timestamp)` in an extension expects. The integer is one
/// `Date(...)` call away and a raw `1735689600000` is not something an
/// extension can do anything useful with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptEntry {
    /// `id`.
    pub id: String,
    /// `parentId`. `None` for a root, which is upstream's `null`.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// `type` — `message`, `custom`, `compaction`, `branch_summary`,
    /// `label`, `session`, …
    #[serde(rename = "type")]
    pub kind: String,
    /// `customType` for `custom` entries. Absent otherwise, so a caller
    /// branching on it sees `undefined` rather than `null`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_type: Option<String>,
    /// `timestamp`, ISO 8601.
    pub timestamp: String,
    /// The entry variant's own fields, spread at the top level.
    #[serde(flatten)]
    pub fields: serde_json::Map<String, serde_json::Value>,
}

/// One node of `ctx.sessionManager.getTree()`'s answer.
///
/// Mirrors upstream's `SessionTreeNode` (`session-manager.ts:53-58`): the
/// entry, its children, and the two label fields, which come from the
/// label-change entries rather than from the node itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptNode {
    /// The entry this node wraps.
    pub entry: TranscriptEntry,
    /// Children, oldest first (upstream sorts by timestamp).
    #[serde(default)]
    pub children: Vec<TranscriptNode>,
    /// The label most recently set on `entry`, or `undefined`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// When that label was set, ISO 8601.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_timestamp: Option<String>,
}

/// `ctx.getContextUsage()` — the three numbers upstream's
/// `ExtensionContext.getContextUsage` returns (`types.ts:290-296`).
///
/// `tokens` and `percent` are nullable on purpose: upstream sets both to
/// `null` after a compaction and before the next response reports usage, and
/// the extension ecosystem branches on that ("unknown yet") rather than on a
/// zero. The wire spelling is upstream's.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    /// Estimated context tokens, or `None` while unknown.
    #[serde(default)]
    pub tokens: Option<f64>,
    /// The active model's context window.
    pub context_window: u64,
    /// Share of the window used, or `None` while `tokens` is unknown.
    #[serde(default)]
    pub percent: Option<f64>,
}

/// `ctx.getSystemPromptOptions()` — the inputs the running session built
/// its system prompt from (`types.ts:357`, upstream's
/// `BuildSystemPromptOptions`).
///
/// Published as the session's own values rather than rebuilt on the getter:
/// the prompt was assembled from these once, and a second assembly could
/// disagree with it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemPromptOptionsInfo {
    /// A custom prompt that replaced the built-in one, when one was set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_prompt: Option<String>,
    /// Tool names the prompt lists.
    #[serde(default)]
    pub selected_tools: Vec<String>,
    /// One-line tool summaries, keyed by tool name.
    #[serde(default)]
    pub tool_snippets: std::collections::BTreeMap<String, String>,
    /// Extra guideline bullets appended to the tool-derived ones.
    #[serde(default)]
    pub prompt_guidelines: Vec<String>,
    /// Text appended after the prompt body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub append_system_prompt: Option<String>,
    /// Working directory the prompt names.
    pub cwd: String,
    /// Pre-loaded context files (`AGENTS.md` / `CLAUDE.md`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_files: Vec<SystemPromptContextFile>,
    /// Pre-loaded skills.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<SystemPromptSkill>,
}

/// One entry of [`SystemPromptOptionsInfo::context_files`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemPromptContextFile {
    /// Path the content was read from.
    pub path: String,
    /// File content, BOM stripped.
    pub content: String,
}

/// One entry of [`SystemPromptOptionsInfo::skills`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemPromptSkill {
    /// Frontmatter `name`.
    pub name: String,
    /// Frontmatter `description`.
    pub description: String,
}

/// `ctx.sessionManager` — upstream's `ReadonlySessionManager`
/// (`core/session-manager.ts:190-206`), all fourteen methods' worth.
///
/// ## Scope
///
/// Upstream's `Pick` has fourteen methods. Six are scalars and are answered
/// from the scalar fields below. The other eight
/// (`getHeader`, `getEntry`, `getEntries`, `getLeafEntry`, `getLabel`,
/// `getBranch`, `getTree`, `buildContextEntries`) are answered from the
/// entry-tree fields, which the host projects in one pass.
///
/// The four derived lists are shipped **pre-computed** rather than as one
/// entry list the shim walks. Three reasons, in order of weight:
///
/// * `buildContextEntries` resolves compaction, which is host policy, not
///   string manipulation — a shim implementation would be a second copy of
///   a rule that decides what the model is shown.
/// * The snapshot is read **once per `ctx`**, and a `ctx` is built per tool
///   call and per command. Walking a transcript in JS on that path is the
///   hot path, and an extension that never touches `ctx.sessionManager`
///   should not pay for it at all — the getter it does not call costs
///   nothing, because the work happened host-side once per publish.
/// * A walk in the shim would need the same orphan and cycle rules the
///   store already applies, and the two would drift.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    /// `getSessionId()`.
    pub session_id: String,
    /// `getSessionFile()` — the session database path. `None` when the
    /// session is not persisted, which is upstream's `undefined`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_file: Option<String>,
    /// `getSessionDir()` — the directory holding the database.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_dir: Option<String>,
    /// `getSessionName()` — the `/name` label, when one was set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_name: Option<String>,
    /// `getCwd()` — the session's working directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// `getLeafId()` — the newest entry on the active branch.
    ///
    /// `None` on a session with no entries yet, which is the case the shim
    /// turns into upstream's "no leaf" answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leaf_id: Option<String>,
    /// `getEntries()` — every entry except the session header, in stored
    /// order. Upstream returns a shallow copy, so an extension mutating
    /// the result cannot corrupt the host's list; the shim hands out a
    /// fresh array per call for the same reason.
    #[serde(default)]
    pub entries: Vec<TranscriptEntry>,
    /// `getBranch()` — the root-to-leaf path, inclusive. Empty when the
    /// session has no leaf, which is upstream's `[]`.
    #[serde(default)]
    pub branch: Vec<TranscriptEntry>,
    /// `getTree()` — roots first, each node's children oldest first.
    #[serde(default)]
    pub tree: Vec<TranscriptNode>,
    /// `buildContextEntries()` — the leaf path with compaction applied.
    #[serde(default)]
    pub context_entries: Vec<TranscriptEntry>,
    /// `getHeader()` — the session header entry, or `null` upstream.
    #[serde(default)]
    pub header: Option<TranscriptEntry>,
}

/// The synchronous half of the session surface: everything a getter reads.
///
/// A struct rather than seven trait methods so the implementor keeps one
/// snapshot behind one lock instead of seven independently-guarded fields
/// that could each be a frame stale. `install_imports` reads it once per
/// `host_session_state()` call, so a caller that asks for
/// `getActiveTools()` and `getThinkingLevel()` in the same expression sees
/// one consistent moment.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshot {
    /// `pi.getActiveTools()` — the allowlist, in the order the session
    /// holds it. Upstream returns a copy of the array, and so does this:
    /// the shim is handed a fresh `Value` on every call, so an extension
    /// that mutates the result cannot corrupt the host's list.
    #[serde(default)]
    pub active_tools: Vec<String>,
    /// `pi.getAllTools()`.
    #[serde(default)]
    pub all_tools: Vec<ToolInfo>,
    /// `pi.getCommands()`.
    #[serde(default)]
    pub commands: Vec<SlashCommandInfo>,
    /// `pi.getSessionName()`. `None` is upstream's `undefined`
    /// (`types.ts:1424`), which a caller branches on, so it must not become
    /// an empty string.
    #[serde(default)]
    pub session_name: Option<String>,
    /// `pi.getThinkingLevel()` — the wire spelling (`"off"` … `"max"`),
    /// not an index.
    ///
    /// A `String` rather than `pi_agent_core::ThinkingLevel` because this
    /// crate deliberately does not depend on `pi-agent-core` either
    /// (see the module docs), and because the shim has to hand the value
    /// across as JSON regardless. Implementors that do have the enum
    /// serialize it with `as_str()`.
    #[serde(default)]
    pub thinking_level: String,
    /// `ctx.model` — the session's active model, or `None` when there is
    /// none (`ctx.model` is `Model | undefined` upstream, and an extension
    /// branching on `if (ctx.model)` must not see a placeholder object).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelInfo>,
    /// `ctx.sessionManager` — the scalar session identity. `None` when the
    /// host has no session to describe (print mode with no file, a test
    /// harness), which the shim turns into a `sessionManager` that reports
    /// every scalar as absent rather than into `undefined` for the object
    /// itself: upstream always has the object, and an extension that reads
    /// `ctx.sessionManager.getSessionId()` in a print-mode command should
    /// get an answer, not a `TypeError`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionInfo>,
    /// `ctx.getContextUsage()` — the driver's own footer numbers, published
    /// with the rest so the getter costs no second lock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_usage: Option<ContextUsage>,
    /// `ctx.scopedModels` — the model scope this session was configured
    /// with (`types.ts:328`).
    ///
    /// Empty means *no scope*, which upstream spells the same way: it
    /// assigns `config.scopedModels ?? []` (`agent-session.ts:384`), so an
    /// unscoped session answers `[]` rather than the whole catalogue. The
    /// distinction matters to a reader — `@narumitw/pi-plan-mode` treats an
    /// empty list as "every model is available" and a non-empty one as the
    /// only ones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scoped_models: Vec<ScopedModelInfo>,
    /// `ctx.getSystemPromptOptions()` — the inputs the prompt was built from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_options: Option<SystemPromptOptionsInfo>,
}

/// One entry of `ctx.scopedModels` (`types.ts:328`, upstream's
/// `{ model, thinkingLevel? }`).
///
/// `thinking_level` is `None` when the scope names the model without naming
/// a reasoning level. Upstream's `config.scopedModels` can carry one per
/// entry; this host's persisted scope (`enabledModels`) is a list of ids, and
/// the global `defaultThinkingLevel` is deliberately **not** substituted —
/// that would report a level the user never set for this model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopedModelInfo {
    /// The model, in the same shape `ctx.model` uses.
    pub model: ModelInfo,
    /// The level this scope entry pinned, when it pinned one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
}

/// Adapter behind the session-level `pi.*` methods.
///
/// The synchronous methods must not block: they run on the JS thread, and
/// an extension calls them from inside render and event handlers. Only
/// [`set_model`](Self::set_model) is async, matching upstream's
/// `setModel(model): Promise<boolean>`.
#[async_trait]
pub trait SessionStateHost: Send + Sync + std::fmt::Debug + 'static {
    /// The current snapshot, or `None` when nothing has been published.
    ///
    /// `None` is a real answer and not a degraded one: a print-mode or
    /// RPC session has no interactive tool allowlist, and the shim turns
    /// `None` into the same empty view a session with no tools would show
    /// (`getActiveTools() === []`, `getSessionName() === undefined`,
    /// `getThinkingLevel() === "off"`).
    fn snapshot(&self) -> Option<SessionSnapshot>;

    /// `pi.setActiveTools(names)`.
    ///
    /// Must publish the new list through [`Self::snapshot`] before
    /// returning, so a `setActiveTools` immediately followed by a
    /// `getActiveTools` in the same expression agrees. The returned
    /// `Err` is reported to the caller through the shim's
    /// `ERR_PI_SDK_UNIMPLEMENTED` path with its message, so a host that
    /// genuinely cannot narrow the list should say why.
    fn set_active_tools(&self, names: Vec<String>) -> Result<(), String> {
        let _ = names;
        Err("the host does not expose a tool allowlist to extensions".to_string())
    }

    /// `pi.setLabel(entryId, label)` — upstream's
    /// `SessionManager::appendLabelChange` (`session-manager.ts:1246`).
    ///
    /// `label` is `None` to clear. Unlike `setActiveTools` and
    /// `setThinkingLevel`, this one **reports failure**: upstream throws
    /// `Entry <id> not found` for an id that is not in the session, and an
    /// extension that labels a stale id after a `/tree` navigation needs to
    /// hear about it rather than watch a label silently not appear. So the
    /// `Err` message is raised in the shim as a plain `Error` with
    /// upstream's text, and a host with no session to label says so
    /// instead.
    fn set_label(&self, entry_id: &str, label: Option<&str>) -> Result<(), String> {
        let _ = (entry_id, label);
        Err("the host does not expose the session entry tree to extensions".to_string())
    }

    /// `pi.setThinkingLevel(level)`.
    ///
    /// The level arrives as the wire spelling. A host that cannot accept
    /// the value returns `Err` with the reason; the shim validates the
    /// spelling itself first, so a `Err` here means the *host* refused,
    /// not that the extension passed nonsense.
    fn set_thinking_level(&self, level: String) -> Result<(), String> {
        let _ = level;
        Err("the host does not expose a thinking level to extensions".to_string())
    }

    /// `pi.setModel(model): Promise<boolean>`.
    ///
    /// `Ok(false)` is upstream's own answer for "not switched": the
    /// target provider is not authenticated
    /// (`types.ts:1415-1419`). `Err` is the host declining the call
    /// outright, which the shim reports as a rejection rather than a
    /// `false`, because the two are different answers to an extension
    /// (`await pi.setModel(m)` then `if (ok) …` must not run on a host
    /// that could not even try).
    async fn set_model(&self, model: serde_json::Value) -> Result<bool, String> {
        let _ = model;
        Err("the host does not expose model selection to extensions".to_string())
    }

    /// `ctx.abort()` — abort the agent operation in flight
    /// (`types.ts:338`).
    ///
    /// This one is a **barrier**, not a courtesy. Upstream's
    /// `agent-session.ts:2651-2656` runs the installed extension abort
    /// handler and otherwise aborts the session, and
    /// `@earendil-works/pi-background-tasks` depends on the effect being
    /// visible to the very next step: its delegate child guard calls
    /// `ctx.abort()` from a `context` handler and documents that
    /// "`ctx.abort()` blocks transport in both supported modes" — the
    /// provider call that follows that handler must see an already-aborted
    /// signal. The same comment records that a *throw* from a `context`
    /// handler "does NOT stop dispatch", so a host that refuses here is not
    /// merely incomplete: it silently disarms a guard whose whole purpose is
    /// to stop the request. A host is expected to make the cancellation
    /// visible before returning, not to queue it.
    ///
    /// `Err` therefore means "there is no turn this host could interrupt",
    /// which is the truthful answer for a header-less session. Upstream has
    /// no return value, so a wired host answers `Ok(())` whether or not a
    /// turn happened to be running.
    fn abort(&self) -> Result<(), String> {
        Err("the host cannot interrupt a running turn".to_string())
    }

    /// `ctx.hasPendingMessages()` — whether prompts are queued behind the
    /// running turn (`agent-session.ts:2658-2660`).
    ///
    /// Upstream answers `pendingMessageCount > 0`. The default here is
    /// `false` rather than `Err`, unlike every other member, because that is
    /// a *real answer* for a host with no queue: upstream's queue only exists
    /// while a turn is streaming, and a host that never runs a turn has
    /// nothing waiting. Answering `Err` would make the shim raise where
    /// `false` is correct; answering `true` would be the guess.
    fn has_pending_messages(&self) -> bool {
        false
    }

    /// `ctx.waitForIdle(): Promise<void>` — resolve once the agent stops
    /// streaming (`types.ts:360`).
    ///
    /// Command-context only upstream, and genuinely asynchronous: the value
    /// is "the turn ended", which no snapshot can carry without the caller
    /// polling it. `Err` is a rejected promise, which is what the shim
    /// forwards — resolving on a host that never waited would let a command
    /// continue as though the turn had finished.
    async fn wait_for_idle(&self) -> Result<(), String> {
        Err("the host does not track a running turn".to_string())
    }

    /// `ctx.getContextUsage()` — `types.ts:344`, the `{tokens,
    /// contextWindow, percent}` triple the footer and several extensions
    /// read to decide whether the next turn needs a compaction first.
    ///
    /// `None` is upstream's own answer for "not known yet" (`types.ts:291`:
    /// a compaction clears the count until the next response reports usage),
    /// so the shim forwards `undefined` rather than a zero-filled triple —
    /// a zero would read as "an empty context" and invite a needless
    /// compaction.
    fn context_usage(&self) -> Option<ContextUsage> {
        // Read out of the published snapshot rather than through a second
        // lock: the loop already rebuilds that snapshot every frame with the
        // footer's own numbers, and a getter that took its own lock would be
        // the second reader of state the driver just wrote.
        self.snapshot().and_then(|snapshot| snapshot.context_usage)
    }

    /// The session-lifecycle half of the command ctx: `ctx.compact()`,
    /// `ctx.newSession()`, `ctx.fork()`, `ctx.navigateTree()`,
    /// `ctx.switchSession()` and `ctx.reload()` (`types.ts:346-388`).
    ///
    /// **One method, not six.** These six all act on the live session, so
    /// they all have to be queued to whichever loop owns it and answered
    /// with its outcome — six separate async globals would give the import
    /// surface six more names to keep stable for what is one dispatch table.
    /// `op` is the ctx method's name (`"compact"`, `"fork"`, …) and
    /// `payload` its argument object (`types.ts`'s `options` bag; empty when
    /// the method takes none), exactly as the shim received it.
    ///
    /// The return value is that method's resolved value: `compact` resolves
    /// `undefined`, the three session replacements resolve
    /// `{cancelled: boolean}` (`types.ts:363-386`), `reload` resolves
    /// `undefined`. `Err` is a rejected promise carrying the reason — a host
    /// with no session to replace must say so rather than resolve
    /// `cancelled: true`, which an extension reads as "the user backed out".
    async fn session_action(
        &self,
        op: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let _ = (op, payload);
        Err("the host does not expose the session lifecycle to extensions".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> SourceInfo {
        SourceInfo {
            path: "/pkg/tools.ts".to_string(),
            source: "pi-example".to_string(),
            scope: "package".to_string(),
            origin: "npm".to_string(),
            base_dir: Some("/pkg".to_string()),
        }
    }

    #[test]
    fn a_snapshot_serializes_with_upstream_field_names() {
        // The shim forwards this JSON to an extension untouched, so the
        // spelling is the contract, not an internal detail. A rename here
        // would show up as `undefined` inside an extension rather than as a
        // compile error anywhere.
        let snapshot = SessionSnapshot {
            active_tools: vec!["bash".to_string()],
            all_tools: vec![ToolInfo {
                name: "bash".to_string(),
                description: "run a command".to_string(),
                parameters: serde_json::json!({"type": "object"}),
                prompt_guidelines: Some(vec!["prefer -y".to_string()]),
                source_info: source(),
            }],
            commands: vec![SlashCommandInfo {
                name: "clear".to_string(),
                description: None,
                source: "builtin".to_string(),
                source_info: source(),
            }],
            session_name: Some("scratch".to_string()),
            thinking_level: "high".to_string(),
            // The `ctx.model` / `ctx.sessionManager` pair is absent here on
            // purpose: this snapshot stands for a host that published
            // nothing about either, and the wire form must omit both keys
            // rather than emit `null`.
            model: None,
            session: None,
            context_usage: None,
            scoped_models: Vec::new(),
            system_prompt_options: None,
        };
        let value = serde_json::to_value(&snapshot).expect("serialize snapshot");
        assert!(value.get("model").is_none(), "absent must stay absent");
        assert!(value.get("session").is_none(), "absent must stay absent");
        assert!(
            value.get("contextUsage").is_none(),
            "an unknown count must stay absent too: {value}"
        );
        assert_eq!(value["activeTools"][0], "bash");
        assert_eq!(value["thinkingLevel"], "high");
        assert_eq!(value["sessionName"], "scratch");
        assert_eq!(value["allTools"][0]["promptGuidelines"][0], "prefer -y");
        assert_eq!(value["allTools"][0]["sourceInfo"]["baseDir"], "/pkg");
        assert_eq!(value["commands"][0]["sourceInfo"]["origin"], "npm");
    }

    #[test]
    fn an_absent_description_stays_absent_rather_than_null() {
        // `SlashCommandInfo.description` is optional upstream, and an
        // extension that checks `cmd.description` has to see `undefined`,
        // not `""` and not `null`.
        let json = serde_json::to_value(SlashCommandInfo {
            name: "clear".to_string(),
            description: None,
            source: "builtin".to_string(),
            source_info: source(),
        })
        .expect("serialize command");
        assert!(json.get("description").is_none());
    }

    #[test]
    fn a_snapshot_round_trips_through_its_own_wire_format() {
        // An implementor on the `pi-coding-agent` side constructs this
        // struct in Rust, but a snapshot that crosses a queue or a cache
        // would be re-read from this JSON. Round-tripping pins that the
        // camelCase rename is symmetric, which is the property that makes
        // the shim's pass-through safe.
        let original = SessionSnapshot {
            active_tools: vec!["bash".to_string(), "read".to_string()],
            session_name: None,
            thinking_level: "off".to_string(),
            ..SessionSnapshot::default()
        };
        let json = serde_json::to_string(&original).expect("serialize");
        let parsed: SessionSnapshot = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, original);
    }

    #[test]
    fn the_default_impls_refuse_rather_than_pretend() {
        // A host that implements nothing gets `Err`, not `Ok(())`. A
        // silent success would let `setActiveTools` read as accepted and
        // then have no effect, which is the failure this port exists to
        // make visible.
        #[derive(Debug)]
        struct Bare;
        #[async_trait]
        impl SessionStateHost for Bare {
            fn snapshot(&self) -> Option<SessionSnapshot> {
                None
            }
        }
        let bare = Bare;
        let refused = bare.set_active_tools(vec!["bash".to_string()]);
        assert!(refused.is_err(), "an unwired host must not claim success");
        assert!(bare.set_thinking_level("high".to_string()).is_err());
        // `abort` is the one whose refusal is load-bearing rather than
        // cosmetic: a host that claims `Ok(())` without cancelling anything
        // tells `pi-background-tasks`' guard its barrier held when the
        // provider call goes out untouched.
        assert!(
            bare.abort().is_err(),
            "a host with no turn in flight must not claim it aborted one"
        );
    }

    #[test]
    fn an_unwired_host_reports_no_pending_messages_and_raises_on_wait() {
        // The two members whose absence is *not* uniformly a refusal:
        // `hasPendingMessages` is a question, and `false` is the honest
        // answer for a host with no queue — only a `true` would be a guess.
        // `waitForIdle` is a promise, so it has to reject rather than resolve
        // on a host that never waited, or a command would continue as though
        // the turn had finished.
        #[derive(Debug)]
        struct Bare;
        #[async_trait]
        impl SessionStateHost for Bare {
            fn snapshot(&self) -> Option<SessionSnapshot> {
                None
            }
        }
        let bare = Bare;
        assert!(!bare.has_pending_messages());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        assert!(runtime.block_on(bare.wait_for_idle()).is_err());
    }

    #[test]
    fn has_guidelines_is_false_for_an_empty_list() {
        // The shim guards `guidelines.length` on this, so an extension that
        // registered `promptGuidelines: []` has to read as "none" rather
        // than as a list it can index into.
        let info = ToolInfo {
            name: "bash".to_string(),
            description: String::new(),
            parameters: serde_json::Value::Null,
            prompt_guidelines: Some(Vec::new()),
            source_info: source(),
        };
        assert!(!info.has_guidelines());
    }
}

#[cfg(test)]
mod context_usage_tests {
    use super::*;

    /// The triple crosses with upstream's field names, and a null count
    /// stays null rather than becoming a zero (`types.ts:290-296`).
    #[test]
    fn context_usage_serializes_with_upstream_field_names() {
        let usage = ContextUsage {
            tokens: Some(2048.0),
            context_window: 100_000,
            percent: Some(2.048),
        };
        let value = serde_json::to_value(usage).expect("serialize");
        assert_eq!(value["contextWindow"], 100_000);
        assert_eq!(value["tokens"], 2048.0);
        assert_eq!(value["percent"], 2.048);

        let unknown = serde_json::to_value(ContextUsage {
            tokens: None,
            context_window: 32_000,
            percent: None,
        })
        .expect("serialize");
        assert!(
            unknown["tokens"].is_null() && unknown["percent"].is_null(),
            "an unknown count must cross as null, not 0: {unknown}"
        );
    }
}
