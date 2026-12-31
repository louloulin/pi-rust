//! `/tree`, `/fork` and `/clone` — session tree navigation and branching.
//!
//! The read side is backend-agnostic ([`SessionStore`], via
//! `crate::session_store::load_store`) and the verbatim copy lives in
//! [`SessionWriter::copy_entries_from`] for SQLite and
//! `jsonl::write_branch` for JSONL; this module is the coding-agent layer
//! that turns them into what the TUI needs:
//!
//! * [`tree_selector`] — the `/tree` overlay, built from the session's
//!   `entry_id`/`parent_entry_id` links and flattened by
//!   [`pi_tui::flatten_tree`] (pre-order, active branch first, gutter
//!   aligned). Values are `tree:<entry_id>`.
//! * [`fork_selector`] — the `/fork` user-message picker. Values are
//!   `fork:<entry_id>`.
//! * [`clone_session`] / [`fork_session`] — create the new upstream-v4
//!   session file. `/clone` copies the whole session entry-for-entry;
//!   `/fork` copies the root-to-selected-message path (inclusive, so the
//!   forked transcript ends at the message the user picked). Neither
//!   touches the source file — it is opened read-only.
//!
//! [`SessionWriter::copy_entries_from`]: pi_session::SessionWriter::copy_entries_from

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Context;
use pi_protocol::{Content, Role, SessionEntry, StopReason};
use pi_session::{DecodedEntry, SessionReader, SessionStore, SessionTreeNode, SessionWriter};
use pi_tui::tree::{
    flatten_tree_folded, tree_selector_items, FoldDirection, TreeItem, TreeLabelEditor, VisibleTree,
};
use pi_tui::Selector;

use crate::commands::session::new_session_id;

/// The `custom_type` a `/tree` label entry is written under, and the marker
/// the reader looks for when it resolves labels.
///
/// Upstream stores a `label` entry type natively; the Rust session model has
/// no such variant (`pi-protocol`), so a label travels as
/// [`SessionEntry::Extension`] and `pi-session`'s writer maps it to a
/// `custom` entry with this `custom_type`.
pub const LABEL_ENTRY_KIND: &str = "label";

/// The labels a session currently carries: `entry_id -> (label, timestamp)`,
/// the label's *own* entry timestamp (upstream `labelTimestampsById`).
type TreeLabels = HashMap<String, (String, i64)>;

/// A freshly created session file produced by [`clone_session`] /
/// [`fork_session`].
#[derive(Debug, Clone)]
pub struct CreatedSession {
    /// Path of the new upstream-v4 SQLite file.
    pub path: PathBuf,
    /// Identifier stamped on its header.
    pub session_id: String,
    /// Number of entries copied into it (excluding the header, which
    /// lives in the `sessions` row).
    pub entries: usize,
}

/// Which entries the `/tree` overlay shows — upstream `tree-selector.ts`
/// `FilterMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TreeFilter {
    /// Hide settings / bookkeeping entries (upstream's default view).
    #[default]
    Default,
    /// Default minus tool results.
    NoTools,
    /// Only user messages.
    UserOnly,
    /// Only entries that carry a label (upstream `labeled-only`:
    /// `flatNode.node.label !== undefined`, `tree-selector.ts:374-376`).
    LabeledOnly,
    /// Everything, including settings / bookkeeping entries.
    All,
}

impl TreeFilter {
    /// Every mode, in upstream's cycle order
    /// (`tree-selector.ts:1064` `cycleForward`).
    pub const CYCLE: [TreeFilter; 5] = [
        TreeFilter::Default,
        TreeFilter::NoTools,
        TreeFilter::UserOnly,
        TreeFilter::LabeledOnly,
        TreeFilter::All,
    ];

    /// The next mode in the cycle (`app.tree.filter.cycleForward`).
    pub fn next(self) -> Self {
        let index = Self::CYCLE
            .iter()
            .position(|mode| *mode == self)
            .unwrap_or(0);
        Self::CYCLE[(index + 1) % Self::CYCLE.len()]
    }

    /// The previous mode in the cycle (`app.tree.filter.cycleBackward`).
    pub fn prev(self) -> Self {
        let index = Self::CYCLE
            .iter()
            .position(|mode| *mode == self)
            .unwrap_or(0);
        Self::CYCLE[(index + Self::CYCLE.len() - 1) % Self::CYCLE.len()]
    }

    /// Parse upstream's mode name (`treeFilterMode` in `settings.json`).
    pub fn parse(name: &str) -> Option<Self> {
        Self::CYCLE.into_iter().find(|mode| mode.name() == name)
    }

    /// `treeFilterMode` from the merged settings, `default` when absent or
    /// not one of upstream's five names (upstream `getTreeFilterMode`).
    pub fn from_settings(merged: &serde_json::Map<String, serde_json::Value>) -> Self {
        merged
            .get("treeFilterMode")
            .and_then(serde_json::Value::as_str)
            .and_then(Self::parse)
            .unwrap_or_default()
    }

    /// Upstream's mode name, as shown in the picker footer.
    pub fn name(self) -> &'static str {
        match self {
            TreeFilter::Default => "default",
            TreeFilter::NoTools => "no-tools",
            TreeFilter::UserOnly => "user-only",
            TreeFilter::LabeledOnly => "labeled-only",
            TreeFilter::All => "all",
        }
    }

    /// Whether `entry` survives this mode, given the session's current
    /// leaf and whether the node carries a user label.
    ///
    /// `is_current_leaf` keeps the active position visible: upstream
    /// never hides the leaf even when its assistant message carries no
    /// text (`tree-selector.ts:341-353`). `has_label` is read from the
    /// session's label entries for `labeled-only`
    /// (`tree-selector.ts:374-376`); label entries themselves are
    /// settings/bookkeeping rows and stay hidden in `default` /
    /// `no-tools`.
    pub fn passes(self, entry: &SessionEntry, is_current_leaf: bool, has_label: bool) -> bool {
        // Upstream hides assistant turns that produced only tool calls
        // unless they errored/aborted or are the active leaf.
        if let SessionEntry::AssistantMessage(message) = entry {
            if !is_current_leaf {
                let has_text = !content_text(&message.content).trim().is_empty();
                let is_error_or_aborted = message.error_message.is_some()
                    || !matches!(message.stop_reason, StopReason::Stop | StopReason::ToolUse);
                if !has_text && !is_error_or_aborted {
                    return false;
                }
            }
        }
        let is_settings_entry = matches!(
            entry,
            SessionEntry::Extension { .. }
                | SessionEntry::Compaction { .. }
                | SessionEntry::Header { .. }
        );
        match self {
            TreeFilter::UserOnly => {
                matches!(entry, SessionEntry::UserMessage(message) if message.role == Role::User)
            }
            TreeFilter::NoTools => {
                !is_settings_entry && !matches!(entry, SessionEntry::ToolResult(_))
            }
            TreeFilter::LabeledOnly => has_label,
            TreeFilter::All => true,
            TreeFilter::Default => !is_settings_entry,
        }
    }
}

/// How the `/tree` overlay is currently viewed: the filter, the folded
/// branch ids and whether labels are drawn as timestamps.
#[derive(Debug, Clone, Default)]
pub struct TreeView {
    /// Active filter mode.
    pub filter: TreeFilter,
    /// Entry ids whose subtree is collapsed.
    pub folded: HashSet<String>,
    /// Draw each labeled row's label timestamp in the description column
    /// (`app.tree.toggleLabelTimestamp`).
    ///
    /// Upstream shows the *label's own* timestamp and only when the row
    /// carries a label (`tree-selector.ts:741-744`). Deviation: an
    /// unlabeled row keeps showing its entry timestamp, so the toggle
    /// stays observable on a tree that has no labels yet.
    pub show_label_timestamps: bool,
    /// The open label editor, if any (`app.tree.editLabel`).
    ///
    /// While this is `Some`, the driver routes every key to it instead of
    /// the picker chords, and the overlay renders its three rows in place
    /// of the tree list — upstream `TreeSelectorComponent.labelInput`
    /// (`tree-selector.ts:1332`).
    pub label_editor: Option<TreeLabelEditor>,
}

/// The `/tree` overlay for a stored session.
///
/// `active_leaf` marks the branch the cursor currently sits on so it is
/// ordered first and gets the `•` marker; pass the session's tip (see
/// [`session_tip`]) when the cursor is at the end of the transcript.
pub fn tree_selector(
    store: &SessionStore,
    session_id: &str,
    active_leaf: Option<&str>,
) -> anyhow::Result<Selector> {
    tree_selector_with(store, session_id, active_leaf, &TreeView::default())
}

/// The stored session in `path`, whichever backend wrote it.
///
/// Every reader in this module goes through this rather than opening a
/// `SessionReader`: a JSONL session has no database to open, and `/tree`,
/// `/fork` and `/clone` have to work on the format the port actually
/// defaults to.
pub fn load(path: &Path) -> anyhow::Result<SessionStore> {
    crate::session_store::load_store(path).map_err(anyhow::Error::msg)
}

/// [`tree_selector`] honouring a [`TreeView`]: filter, folds and the
/// label/timestamp column.
///
/// The fold set is applied while flattening (a folded node keeps its own
/// row and loses its subtree), matching upstream's `applyFilter`, where
/// `foldedNodes` is consulted after the filter mode has pruned the tree.
/// Filtering therefore happens *before* folding, so a node's foldability
/// is computed from its visible children (`isFoldable` in
/// `tree-selector.ts:1106`).
pub fn tree_selector_with(
    store: &SessionStore,
    session_id: &str,
    active_leaf: Option<&str>,
    view: &TreeView,
) -> anyhow::Result<Selector> {
    let labels = read_labels(store, session_id)?;
    let rows = tree_rows_with(store, session_id, active_leaf, view, &labels)?;
    let selector_items = tree_selector_items(&rows)
        .into_iter()
        .map(|mut item| {
            item.value = format!("tree:{}", item.value);
            item
        })
        .collect::<Vec<_>>();
    let selector = Selector::new("Session tree", selector_items)
        .searchable(true)
        .with_max_visible(15)
        .with_footer(tree_footer(view));
    // Upstream swaps the tree container for the label input
    // (`tree-selector.ts:1364-1382`); the shared list draws the input's rows
    // in place of the item list, keeping the title and footer.
    Ok(match &view.label_editor {
        Some(editor) => selector.with_body(editor.render_lines()),
        None => selector,
    })
}

/// The visible rows of the current `/tree` view, in display order.
///
/// [`tree_selector_with`] renders exactly these rows; the driver reads
/// them back to answer the fold chords, which need the rows' `indent` /
/// `foldable` metadata rather than the flattened selector items.
/// Upstream keeps the equivalent maps (`visibleParentMap` /
/// `visibleChildrenMap`) inside `tree-selector.ts`.
pub fn tree_rows(
    store: &SessionStore,
    session_id: &str,
    active_leaf: Option<&str>,
    view: &TreeView,
) -> anyhow::Result<Vec<pi_tui::tree::TreeRow>> {
    let labels = read_labels(store, session_id)?;
    tree_rows_with(store, session_id, active_leaf, view, &labels)
}

/// [`tree_rows`] with the session's labels already resolved.
fn tree_rows_with(
    store: &SessionStore,
    session_id: &str,
    active_leaf: Option<&str>,
    view: &TreeView,
    labels: &TreeLabels,
) -> anyhow::Result<Vec<pi_tui::tree::TreeRow>> {
    let items = tree_items_with(store, session_id, active_leaf, view, labels)?;
    Ok(flatten_tree_folded(&items, active_leaf, &view.folded))
}

/// The filtered forest behind the current `/tree` view, before flattening.
///
/// [`tree_rows_with`] flattens these; [`fold_chord`] needs the tree shape
/// itself, because a chord has to ask whether the selected node is foldable
/// and which rows are its nearest *visible* relatives.
fn tree_items_with(
    store: &SessionStore,
    session_id: &str,
    active_leaf: Option<&str>,
    view: &TreeView,
    labels: &TreeLabels,
) -> anyhow::Result<Vec<TreeItem>> {
    let roots = store.tree();
    let _ = session_id;
    Ok(roots
        .iter()
        .filter_map(|node| to_tree_item(node, active_leaf, view, labels))
        .collect())
}

/// What a fold chord did — upstream `tree-selector.ts:1002-1017`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FoldOutcome {
    /// The fold set changed; the cursor stays on the same row.
    Toggled,
    /// The cursor moves to this entry id (no `tree:` prefix).
    Moved(String),
}

/// Apply `app.tree.foldOrUp` / `app.tree.unfoldOrDown` to `view`.
///
/// Upstream folds the selected node when it is foldable and unfolded,
/// unfolds it when it is folded, and otherwise walks the visible tree to
/// the branch segment start in that direction. `current` is the plain entry
/// id of the selected row.
pub fn fold_chord(
    store: &SessionStore,
    session_id: &str,
    active_leaf: Option<&str>,
    view: &mut TreeView,
    current: &str,
    direction: FoldDirection,
) -> anyhow::Result<FoldOutcome> {
    let labels = read_labels(store, session_id)?;
    let items = tree_items_with(store, session_id, active_leaf, view, &labels)?;
    let visible = VisibleTree::new(&items, active_leaf, &view.folded);
    let is_folded = view.folded.contains(current);
    match direction {
        FoldDirection::Up if visible.is_foldable(current) && !is_folded => {
            view.folded.insert(current.to_string());
            Ok(FoldOutcome::Toggled)
        }
        FoldDirection::Down if is_folded => {
            view.folded.remove(current);
            Ok(FoldOutcome::Toggled)
        }
        _ => Ok(FoldOutcome::Moved(
            visible.segment_start(current, direction),
        )),
    }
}

/// Resolve the session's active labels — upstream `_buildIndex`'s
/// `labelsById` / `labelTimestampsById` pass (`session-manager.ts:974-990`).
///
/// Entries are read in order, so a later label entry overrides an earlier
/// one and a `null` / empty label removes the target's label. The payload
/// is accepted in both shapes the port can meet: its own writes
/// (`{targetId, label}`, mapped back from a `custom` entry) and an
/// upstream-written `label` entry, whose `pi-session` reader passes the
/// whole payload through.
fn read_labels(store: &SessionStore, session_id: &str) -> anyhow::Result<TreeLabels> {
    let _ = session_id;
    let mut labels = TreeLabels::new();
    for entry in &store.entries {
        let SessionEntry::Extension { kind, payload, .. } = &entry.entry else {
            continue;
        };
        if kind != LABEL_ENTRY_KIND {
            continue;
        }
        let Some(target) = payload
            .get("targetId")
            .or_else(|| payload.get("target_id"))
            .and_then(|value| value.as_str())
        else {
            continue;
        };
        match payload.get("label").and_then(|value| value.as_str()) {
            Some(label) if !label.is_empty() => {
                labels.insert(target.to_string(), (label.to_string(), entry.timestamp));
            }
            _ => {
                labels.remove(target);
            }
        }
    }
    Ok(labels)
}

/// Append a `/tree` label entry for `target_id`; `None` removes the label.
///
/// Mirrors upstream `SessionManager.appendLabelChange`
/// (`session-manager.ts:1246-1267`): the entry is appended under the
/// session's current leaf (the writer's `last_entry_id`, which `/tree`
/// navigation persists in the session metadata), and [`read_labels`]
/// resolves the latest entry per target. The Rust session model has no
/// `label` variant, so it travels as a `custom` entry with
/// `custom_type = "label"` holding `{targetId, label}`.
pub fn append_label_change(
    database: &Path,
    _session_id: &str,
    target_id: &str,
    label: Option<&str>,
) -> anyhow::Result<()> {
    let entry = SessionEntry::Extension {
        extension: LABEL_ENTRY_KIND.to_string(),
        kind: LABEL_ENTRY_KIND.to_string(),
        payload: serde_json::json!({ "targetId": target_id, "label": label }),
    };
    crate::session_store::append_entry(
        database.parent().unwrap_or(Path::new(".")),
        crate::session_store::kind_of(database).unwrap_or(crate::session_store::StorageKind::Jsonl),
        Some(database),
        &entry,
    )
    .map(|_| ())
    .map_err(anyhow::Error::msg)
    .with_context(|| format!("appending the label for {target_id:?}"))
}

/// The current label string stored for `target_id`, if any.
///
/// Wraps [`read_labels`] so the label editor can pre-fill its buffer
/// with the node's most recent non-empty label (upstream `Input.setValue`
/// in `tree-selector.ts:1291-1293`).
pub fn current_label_for_entry(
    database: &Path,
    session_id: &str,
    target_id: &str,
) -> anyhow::Result<Option<String>> {
    let store = load(database)?;
    let labels = read_labels(&store, session_id)?;
    Ok(labels
        .get(target_id)
        .map(|(label, _timestamp)| label.clone()))
}

/// The `/tree` help footer — upstream `TREE_HELP_ITEMS`
/// (`tree-selector.ts:1219-1236`), with the current filter folded in so
/// the active view is visible without opening `/hotkeys`.
fn tree_footer(view: &TreeView) -> Vec<String> {
    vec![
        "  ↑/↓ move · ←/→ page · ctrl+← branch · shift+l label · shift+t label time".to_string(),
        "  ctrl+d default · ctrl+t no-tools · ctrl+u user-only · ctrl+l labeled-only · ctrl+a all"
            .to_string(),
        format!(
            "  ctrl+o cycle forward · shift+ctrl+o back · filter: {}{}",
            view.filter.name(),
            if view.folded.is_empty() {
                String::new()
            } else {
                format!(" · {} folded", view.folded.len())
            }
        ),
    ]
}

/// The `/fork` user-message picker. Values are `fork:<entry_id>`.
///
/// Mirrors `getUserMessagesForForking` (`agent-session.ts:3337`): only
/// user messages with non-empty text are offered, in entry order.
pub fn fork_selector(store: &SessionStore, session_id: &str) -> anyhow::Result<Selector> {
    let _ = session_id;
    let items = store
        .entries
        .iter()
        .filter_map(|entry| {
            let SessionEntry::UserMessage(message) = &entry.entry else {
                return None;
            };
            if message.role != Role::User {
                return None;
            }
            let text = content_text(&message.content);
            let text = normalize(&text);
            if text.is_empty() {
                return None;
            }
            let entry_id = entry.entry_id.clone()?;
            Some(
                pi_tui::SelectorItem::new(format!("fork:{entry_id}"), text)
                    .with_description(format!("seq {}", entry.seq)),
            )
        })
        .collect::<Vec<_>>();
    Ok(Selector::new("Fork from a user message", items)
        .searchable(true)
        .with_max_visible(10))
}

/// The id of the session's current tip (highest `seq`, then highest
/// `id`), i.e. the default active leaf for [`tree_selector`].
pub fn session_tip(store: &SessionStore, session_id: &str) -> anyhow::Result<Option<String>> {
    let _ = session_id;
    Ok(store
        .entries
        .iter()
        .rev()
        .find_map(|entry| entry.entry_id.clone()))
}

/// Human-readable, single-line text for one entry, mirroring upstream
/// `tree-selector.ts` `getEntryDisplayText` (without theme colours).
pub fn entry_display_text(entry: &SessionEntry) -> String {
    match entry {
        SessionEntry::Header { id, .. } => format!("[header: {id}]"),
        SessionEntry::UserMessage(message) => {
            format!("user: {}", normalize(&content_text(&message.content)))
        }
        SessionEntry::AssistantMessage(message) => {
            let text = normalize(&content_text(&message.content));
            if !text.is_empty() {
                format!("assistant: {text}")
            } else if matches!(message.stop_reason, StopReason::Aborted) {
                "assistant: (aborted)".to_string()
            } else if let Some(error) = &message.error_message {
                let error: String = normalize(error).chars().take(80).collect();
                format!("assistant: {error}")
            } else {
                "assistant: (no content)".to_string()
            }
        }
        SessionEntry::ToolResult(result) => {
            if result.is_error {
                "[tool error]".to_string()
            } else {
                "[tool result]".to_string()
            }
        }
        SessionEntry::ToolCall(call) => format!("[tool: {}]", call.name),
        SessionEntry::Extension {
            extension,
            kind,
            payload,
        } => {
            if extension == "branch_summary" {
                let summary = payload
                    .get("summary")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default();
                format!("[branch summary]: {}", normalize(summary))
            } else if kind == LABEL_ENTRY_KIND {
                // Upstream `tree-selector.ts:839-840`.
                let label = payload
                    .get("label")
                    .and_then(|value| value.as_str())
                    .unwrap_or("(cleared)");
                format!("[label: {label}]")
            } else {
                format!("[custom: {kind}]")
            }
        }
        SessionEntry::Compaction { tokens_before, .. } => {
            format!("[compaction: {}k tokens]", tokens_before / 1000)
        }
    }
}

/// Copy the whole session into a new file. The source is only read.
///
/// `source_path` names the file, not a `SessionReader`: the copy has to work
/// on the backend the session actually uses, and the two write the copy
/// differently (a verbatim row copy versus re-chained JSONL lines).
pub fn clone_session(
    directory: &Path,
    source_path: &Path,
    source_session_id: &str,
) -> anyhow::Result<CreatedSession> {
    create_copy(directory, source_path, source_session_id, None, None)
}

/// [`clone_session`] with an explicit id for the copy (`--fork` combined
/// with `--session-id`). `None` mints a fresh id.
pub fn clone_session_with_id(
    directory: &Path,
    source_path: &Path,
    source_session_id: &str,
    copy_id: Option<&str>,
) -> anyhow::Result<CreatedSession> {
    create_copy(directory, source_path, source_session_id, None, copy_id)
}

/// Copy the root-to-`entry_id` path (inclusive) into a new file. The
/// source is only read.
///
/// Upstream `createBranchedSession`: the new file holds the entries from
/// the root down to the selected one, each keeping its own id and its
/// parent re-chained to the previous *kept* entry.
pub fn fork_session(
    directory: &Path,
    source_path: &Path,
    source_session_id: &str,
    entry_id: &str,
) -> anyhow::Result<CreatedSession> {
    let store = load(source_path)?;
    let path_ids = ancestry(&store.entries, entry_id)
        .with_context(|| format!("resolving the fork path for {entry_id:?}"))?;
    if path_ids.is_empty() {
        anyhow::bail!("entry {entry_id:?} has no entries to fork");
    }
    create_copy(
        directory,
        source_path,
        source_session_id,
        Some(path_ids),
        None,
    )
}

/// The root-to-`entry_id` path, inclusive, by walking parent links.
///
/// Cycle-guarded: a session this port wrote cannot loop, but a hand-edited
/// file can, and a `/fork` on a corrupt session should fail rather than hang
/// the TUI. `entry_id` is returned even when it is not in the store, so the
/// caller reports "no entries to fork" rather than pretending it copied.
fn ancestry(entries: &[DecodedEntry], entry_id: &str) -> anyhow::Result<Vec<String>> {
    let by_id: HashMap<&str, &DecodedEntry> = entries
        .iter()
        .filter_map(|entry| entry.entry_id.as_deref().map(|id| (id, entry)))
        .collect();
    let mut path: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut cursor = by_id.get(entry_id).copied();
    while let Some(entry) = cursor {
        let Some(id) = entry.entry_id.as_deref() else {
            break;
        };
        if !seen.insert(id) {
            break;
        }
        path.push(id.to_string());
        cursor = entry
            .parent_entry_id
            .as_deref()
            .and_then(|parent| by_id.get(parent).copied());
    }
    path.reverse();
    Ok(path)
}

/// The stored entries on the root-to-`entry_id` path, in root-first order.
///
/// `/tree` navigation renders exactly these, so a `/tree` jump and a
/// `--continue` of the file that jump produced show the same conversation.
pub fn ancestry_entries(entries: &[DecodedEntry], entry_id: &str) -> Vec<SessionEntry> {
    let Ok(path_ids) = ancestry(entries, entry_id) else {
        return Vec::new();
    };
    let wanted: HashSet<&str> = path_ids.iter().map(String::as_str).collect();
    entries
        .iter()
        .filter(|entry| {
            entry
                .entry_id
                .as_deref()
                .is_some_and(|id| wanted.contains(id))
        })
        .map(|entry| entry.entry.clone())
        .collect()
}

/// Entries abandoned by navigating from `old_leaf` to `target`, oldest
/// first, plus the deepest common ancestor of the two positions — upstream
/// `collectEntriesForBranchSummary`.
///
/// The walk goes from the old leaf up to (not including) the common
/// ancestor and does not stop at compaction boundaries: their summaries
/// become context. No old leaf means nothing to summarize.
pub fn collect_branch_summary_entries(
    entries: &[DecodedEntry],
    old_leaf: Option<&str>,
    target: &str,
) -> (Vec<SessionEntry>, Option<String>) {
    let Some(old_leaf) = old_leaf else {
        return (Vec::new(), None);
    };
    let old_path: HashSet<String> = ancestry(entries, old_leaf)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let common_ancestor = ancestry(entries, target)
        .unwrap_or_default()
        .into_iter()
        .rev()
        .find(|id| old_path.contains(id));
    let by_id: HashMap<&str, &DecodedEntry> = entries
        .iter()
        .filter_map(|entry| entry.entry_id.as_deref().map(|id| (id, entry)))
        .collect();
    let mut collected = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut cursor = Some(old_leaf);
    while let Some(id) = cursor {
        if common_ancestor.as_deref() == Some(id) || !seen.insert(id) {
            break;
        }
        let Some(entry) = by_id.get(id) else {
            break;
        };
        collected.push(entry.entry.clone());
        cursor = entry.parent_entry_id.as_deref();
    }
    collected.reverse();
    (collected, common_ancestor)
}

/// Write a copy of `source_path`'s session into a fresh file under
/// `directory`.
///
/// SQLite copies the stored rows verbatim
/// ([`SessionWriter::copy_entries_from`]); JSONL re-chains the selected
/// lines into a new file whose header records where it branched from
/// (`jsonl::write_branch`). Both keep the entries' own ids, so an extension
/// holding an id from the source still resolves it in the copy.
fn create_copy(
    directory: &Path,
    source_path: &Path,
    source_session_id: &str,
    entry_ids: Option<Vec<String>>,
    copy_id: Option<&str>,
) -> anyhow::Result<CreatedSession> {
    std::fs::create_dir_all(directory)
        .with_context(|| format!("creating session directory {}", directory.display()))?;
    let kind = crate::session_store::kind_of(source_path)
        .unwrap_or(crate::session_store::StorageKind::Jsonl);
    let session_id = copy_id.map_or_else(new_session_id, str::to_string);
    let timestamp = crate::session_store::iso_timestamp_now();
    let path = directory.join(crate::session_store::session_file_name(
        kind,
        &timestamp,
        &session_id,
    ));
    let header = crate::session_store::SessionHeader {
        parent_session: Some(source_path.display().to_string()),
        ..crate::session_store::SessionHeader::new(
            session_id.clone(),
            &std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        )
    };

    let result = match kind {
        crate::session_store::StorageKind::Sqlite => {
            let source = SessionReader::open(source_path)
                .with_context(|| format!("opening {}", source_path.display()))?;
            let writer = SessionWriter::open(&path)
                .with_context(|| format!("creating session file {}", path.display()))?;
            writer
                .write_header(SessionEntry::Header {
                    id: session_id.clone(),
                    created_at: chrono::Utc::now(),
                    version: env!("CARGO_PKG_VERSION").to_string(),
                })
                .and_then(|()| {
                    writer.copy_entries_from(&source, source_session_id, entry_ids.as_deref())
                })
                .and_then(|entries| {
                    writer.checkpoint()?;
                    Ok(entries)
                })
                .with_context(|| format!("copying session {source_session_id:?}"))
        }
        crate::session_store::StorageKind::Jsonl => {
            let (_, wire, _) = crate::session_store::jsonl::read_lines(source_path)
                .map_err(|err| anyhow::anyhow!("{err}"))?;
            let selected: Vec<crate::session_store::jsonl::WireEntry> = match &entry_ids {
                // `/clone` keeps everything (minus labels, which
                // `write_branch` drops and the caller restores as entries).
                None => wire,
                Some(ids) => {
                    let wanted: HashSet<&str> = ids.iter().map(String::as_str).collect();
                    wire.into_iter()
                        .filter(|entry| entry.id.as_deref().is_some_and(|id| wanted.contains(id)))
                        .collect()
                }
            };
            crate::session_store::jsonl::write_branch(&path, &header, &selected)
                .map_err(|err| anyhow::anyhow!("{err}"))
                .with_context(|| format!("copying session {source_session_id:?}"))
        }
    };

    match result {
        Ok(entries) => Ok(CreatedSession {
            path,
            session_id,
            entries,
        }),
        Err(err) => {
            // Never leave a half-written session behind.
            let _ = std::fs::remove_file(&path);
            Err(err)
        }
    }
}

/// Turn one tree node into the generic [`TreeItem`] the `pi-tui`
/// flattener consumes, dropping the subtree rooted at a node the filter
/// rejects.
///
/// `None` means the node is filtered out at this level; its children are
/// dropped with it, exactly like upstream's `flatNodes` — a filtered-out
/// parent takes its subtree out of the visible list.
fn to_tree_item(
    node: &SessionTreeNode,
    active_leaf: Option<&str>,
    view: &TreeView,
    labels: &TreeLabels,
) -> Option<TreeItem> {
    let entry_id = node.entry.entry_id.clone();
    let is_current_leaf = entry_id.as_deref() == active_leaf;
    let active_label = entry_id.as_deref().and_then(|id| labels.get(id));
    if !view
        .filter
        .passes(&node.entry.entry, is_current_leaf, active_label.is_some())
    {
        return None;
    }
    let children = node
        .children
        .iter()
        .filter_map(|child| to_tree_item(child, active_leaf, view, labels))
        .collect::<Vec<_>>();
    let value = entry_id.unwrap_or_else(|| format!("seq:{}", node.entry.seq));
    let item = TreeItem::new(value, entry_display_text(&node.entry.entry))
        .with_user_label(active_label.map(|(label, _)| label.clone()));
    let item = match view.show_label_timestamps {
        // Upstream uses the label's own timestamp, and only when the row is
        // labeled (`tree-selector.ts:741-744`). An unlabeled row keeps the
        // entry timestamp here so the toggle stays observable on a tree
        // with no labels yet.
        true => {
            let timestamp = active_label
                .map(|(_, timestamp)| *timestamp)
                .unwrap_or(node.entry.timestamp);
            item.with_description(format_timestamp(timestamp))
        }
        false => item,
    };
    Some(item.with_children(children))
}

/// `HH:MM:SS` for an entry timestamp (milliseconds since the epoch).
fn format_timestamp(ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(ms, 0)
        .map(|t| t.format("%H:%M:%S").to_string())
        .unwrap_or_else(|| format!("@{ms}"))
}

/// Concatenate the text blocks of a message, mirroring upstream's
/// `extractContent`.
pub fn content_text(blocks: &[Content]) -> String {
    let mut parts = Vec::new();
    for block in blocks {
        match block {
            Content::Text(text) => parts.push(text.text.clone()),
            Content::ToolResult(result) => {
                if let Content::Text(text) = &*result.content {
                    parts.push(text.text.clone());
                }
            }
            Content::Image(_) | Content::ToolCall(_) | Content::Thinking(_) => {}
        }
    }
    parts.join("\n")
}

/// Collapse newline / tab runs into single spaces, like upstream's
/// `normalize`.
fn normalize(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            '\n' | '\r' | '\t' => ' ',
            other => other,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_protocol::{Message, TextContent};

    fn user_entry(text: &str) -> SessionEntry {
        SessionEntry::UserMessage(Message {
            role: Role::User,
            content: vec![Content::Text(TextContent {
                text: text.to_string(),
            })],
            model: None,
        })
    }

    #[test]
    fn user_message_display_is_a_single_line() {
        assert_eq!(
            entry_display_text(&user_entry("hello\nworld\t!")),
            "user: hello world !"
        );
    }

    #[test]
    fn content_text_joins_text_blocks() {
        let blocks = vec![
            Content::Text(TextContent { text: "a".into() }),
            Content::Text(TextContent { text: "b".into() }),
        ];
        assert_eq!(content_text(&blocks), "a\nb");
    }
}
