//! The `pi.inbox` document and boundary placement. Port of `harness/inbox.ts`.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::docs::{from_object, to_object, update_doc};
use super::types::{InputEntry, QueueMode, UserInput};
use crate::documents::{define_doc, DocToken};
use crate::entries::USER_ENTRY_KIND;
use crate::error::{Error, Result};
use crate::ids::{ConversationId, EntryId, SubmissionId};
use crate::session::{DocDraft, Tx};
use crate::types::{
    ContextEdit, DocumentSemantics, DraftHead, EntryDraft, EntryRecord, ForkPolicy, HistoryPolicy,
    JsonObject, SubmissionSettlement,
};

/// Kind of a queued item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InboxMode {
    /// Input placed at the next tool boundary.
    Steer,
    /// Input placed when the run ends.
    FollowUp,
    /// An entry write.
    Write,
}

/// A queued submission: user input for a run, with the entry it is placed as when not `pi.user`, or an entry write.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InboxItem {
    /// The submission.
    pub id: SubmissionId,
    /// Kind.
    pub mode: InboxMode,
    /// The user content of an input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    /// The input's entry (`{kind, data?}`), or a write's `EntryDraft` as plain JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<Value>,
}

/// Built-in queue of one conversation's submissions waiting for a boundary, in ID order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InboxState {
    /// The queue.
    #[serde(default)]
    pub items: Vec<InboxItem>,
}

static INBOX_DOC: LazyLock<DocToken> = LazyLock::new(|| {
    define_doc(
        "pi.inbox",
        1,
        DocumentSemantics::Conversation {
            history: HistoryPolicy::Latest,
            fork: ForkPolicy::Initial,
        },
        || {
            let mut object = JsonObject::new();
            object.insert("items".into(), Value::Array(Vec::new()));
            object
        },
    )
    .checkpoint_when(|value, _, _| {
        value
            .get("items")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
    })
    .build()
    .expect("pi.inbox definition is valid")
});

/// Built-in inbox document.
pub fn inbox_doc() -> &'static DocToken {
    &INBOX_DOC
}

/// The settings a boundary reads, on the Session line.
#[derive(Clone, Copy, Debug)]
pub struct QueueModes {
    /// Steering mode.
    pub steering_mode: QueueMode,
    /// Follow-up mode.
    pub follow_up_mode: QueueMode,
}

/// Where a boundary sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundaryAt {
    /// After a tool round.
    PostTools,
    /// At the end of a run.
    Final,
}

/// What a boundary reads before the commit's first table write, and the newest head it has seen so far.
pub struct Boundary {
    /// The conversation.
    pub conversation_id: ConversationId,
    draft: DocDraft,
    original: JsonObject,
    /// The inbox items; written back by [`Boundary::flush`].
    pub items: Vec<InboxItem>,
    steering_mode: QueueMode,
    follow_up_mode: QueueMode,
    /// Start of the active range, the newest head marker's `head`; advanced by heads written in this commit.
    pub head: Option<EntryId>,
}

impl Boundary {
    /// Write the items back to `pi.inbox`.
    pub fn flush(&self) -> Result<()> {
        let state = InboxState {
            items: self.items.clone(),
        };
        let next = to_object(&state)?;
        if next != self.original {
            self.draft.replace(next)?;
        }
        Ok(())
    }
}

/// Selected user items, in ID order, and whether a `head: "self"` write (a reset) was placed.
pub struct BoundaryResult {
    /// Placed user submissions.
    pub users: Vec<SubmissionId>,
    /// A reset was selected.
    pub reset: bool,
}

/// Read what a boundary needs. Table reads must precede the commit's first table write, so callers prepare the
/// boundary at the start of their commit.
pub async fn prepare_boundary(
    tx: &Tx,
    conversation_id: ConversationId,
    modes: QueueModes,
) -> Result<Boundary> {
    let head = tx
        .latest_head_marker(conversation_id)
        .await?
        .and_then(|marker| marker.head);
    let draft = tx.doc(inbox_doc(), conversation_id).await?;
    let original = draft.get()?;
    let state: InboxState = from_object(original.clone())?;
    Ok(Boundary {
        conversation_id,
        draft,
        original,
        items: state.items,
        steering_mode: modes.steering_mode,
        follow_up_mode: modes.follow_up_mode,
        head,
    })
}

/// An `EntryDraft` as plain JSON.
pub fn entry_draft_to_json(draft: &EntryDraft) -> Value {
    let mut object = JsonObject::new();
    object.insert("kind".into(), json!(draft.kind));
    if let Some(model) = &draft.model {
        object.insert("model".into(), Value::Array(model.clone()));
    }
    if let Some(data) = &draft.data {
        object.insert("data".into(), data.clone());
    }
    match draft.head {
        Some(DraftHead::SelfEntry) => {
            object.insert("head".into(), json!("self"));
        }
        Some(DraftHead::Entry(id)) => {
            object.insert("head".into(), json!(id.0));
        }
        None => {}
    }
    if let Some(edits) = &draft.edits {
        object.insert(
            "edits".into(),
            serde_json::to_value(edits).unwrap_or(Value::Null),
        );
    }
    Value::Object(object)
}

/// The inverse of [`entry_draft_to_json`].
pub fn entry_draft_from_json(value: &Value) -> Result<EntryDraft> {
    let object = value
        .as_object()
        .ok_or_else(|| Error::msg("An inbox write entry must be an object"))?;
    let kind = object
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::msg("An inbox write entry needs a kind"))?;
    let mut draft = EntryDraft::new(kind);
    if let Some(model) = object.get("model").and_then(Value::as_array) {
        draft.model = Some(model.clone());
    }
    if let Some(data) = object.get("data") {
        draft.data = Some(data.clone());
    }
    match object.get("head") {
        Some(Value::String(text)) if text == "self" => draft.head = Some(DraftHead::SelfEntry),
        Some(Value::Number(number)) => {
            if let Some(id) = number.as_u64() {
                draft.head = Some(DraftHead::Entry(EntryId(id)));
            }
        }
        _ => {}
    }
    if let Some(edits) = object.get("edits") {
        draft.edits = Some(serde_json::from_value::<Vec<ContextEdit>>(edits.clone())?);
    }
    Ok(draft)
}

/// Place the queued items a boundary selects: every write, the first or all steers, and at `Final` the first or all
/// follow-ups. A selected reset turns a `PostTools` boundary into `Final`. Writes are placed first and user items after
/// them, each in ID order, so user items queued before a reset run in the new context. A write whose head targets an
/// entry before the active range, including a range started earlier in this commit, is stale. Selected and stale items
/// are removed positionally. Writes the inbox back.
pub async fn apply_boundary(
    tx: &Tx,
    boundary: &mut Boundary,
    at: BoundaryAt,
    now: u64,
) -> Result<BoundaryResult> {
    let conversation_id = boundary.conversation_id;
    let reset = has_queued_reset(&boundary.items);
    let is_final = at == BoundaryAt::Final || reset;
    let pick = |items: &[InboxItem], mode: InboxMode, queue_mode: QueueMode| -> Vec<usize> {
        let indexes: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.mode == mode)
            .map(|(index, _)| index)
            .collect();
        match queue_mode {
            QueueMode::All => indexes,
            QueueMode::OneAtATime => indexes.into_iter().take(1).collect(),
        }
    };
    let writes: Vec<usize> = boundary
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.mode == InboxMode::Write)
        .map(|(index, _)| index)
        .collect();
    let mut users = pick(&boundary.items, InboxMode::Steer, boundary.steering_mode);
    if is_final {
        users.extend(pick(
            &boundary.items,
            InboxMode::FollowUp,
            boundary.follow_up_mode,
        ));
    }
    users.sort_unstable();

    for &index in &writes {
        let item = boundary.items[index].clone();
        let draft = entry_draft_from_json(item.entry.as_ref().unwrap_or(&Value::Null))?;
        if is_stale(boundary, &draft) {
            tx.settle_submission(
                item.id,
                SubmissionSettlement::Unanswered {
                    reason: "stale".to_owned(),
                    detail: None,
                },
            )?;
            continue;
        }
        let head = draft.head;
        let entry = tx.append_entry(conversation_id, draft).await?;
        match head {
            Some(DraftHead::SelfEntry) => boundary.head = Some(entry.id),
            Some(DraftHead::Entry(id)) => boundary.head = Some(id),
            None => {}
        }
        tx.place_submission(item.id, entry.id)?;
    }
    let mut placed = Vec::new();
    for &index in &users {
        let item = boundary.items[index].clone();
        let entry = item
            .entry
            .as_ref()
            .and_then(|value| serde_json::from_value::<InputEntry>(value.clone()).ok());
        let content = item.content.clone().unwrap_or(Value::Null);
        let appended = append_input(tx, conversation_id, &content, entry.as_ref(), now).await?;
        tx.place_submission(item.id, appended.id)?;
        placed.push(item.id);
    }
    let mut removed: Vec<usize> = writes.into_iter().chain(users).collect();
    removed.sort_unstable_by(|a, b| b.cmp(a));
    for index in removed {
        boundary.items.remove(index);
    }
    boundary.flush()?;
    Ok(BoundaryResult {
        users: placed,
        reset,
    })
}

/// Append the entry an input is placed as: `entry`'s kind and data, or `pi.user`, with the user message of `content`.
pub async fn append_input(
    tx: &Tx,
    conversation_id: ConversationId,
    content: &UserInput,
    entry: Option<&InputEntry>,
    now: u64,
) -> Result<EntryRecord> {
    let message = json!({"role": "user", "content": content, "timestamp": now});
    let mut draft = match entry {
        None => EntryDraft::new(USER_ENTRY_KIND),
        Some(entry) => {
            let mut draft = EntryDraft::new(entry.kind.clone());
            draft.data = entry.data.clone();
            draft
        }
    };
    draft.model = Some(vec![message]);
    tx.append_entry(conversation_id, draft).await
}

/// The kind and data of an input's entry as strict JSON, without other fields an untyped caller might pass.
pub fn pick_input_entry(entry: &InputEntry) -> Value {
    match &entry.data {
        Some(data) => json!({"kind": entry.kind, "data": data}),
        None => json!({"kind": entry.kind}),
    }
}

/// Whether a write is display-only: it has no `model`, `head`, or `edits` (present counts, even if empty), so it
/// changes nothing the model sees and needs no boundary.
pub fn is_display_only(entry: &EntryDraft) -> bool {
    entry.model.is_none() && entry.head.is_none() && entry.edits.is_none()
}

/// Whether a reset (`head: "self"` write) is queued; entries appended before it leave the active range when it lands.
pub fn has_queued_reset(items: &[InboxItem]) -> bool {
    items.iter().any(|item| {
        item.mode == InboxMode::Write
            && item
                .entry
                .as_ref()
                .and_then(|entry| entry.get("head"))
                .and_then(Value::as_str)
                == Some("self")
    })
}

/// Whether a head write targets an entry before the active range, so placing it would bring back cut history.
pub fn is_stale(boundary: &Boundary, entry: &EntryDraft) -> bool {
    matches!((entry.head, boundary.head), (Some(DraftHead::Entry(head)), Some(start)) if head < start)
}

/// Remove a withdrawn submission's item; the caller settles the submission.
pub async fn remove_inbox_item(
    tx: &Tx,
    conversation_id: ConversationId,
    id: SubmissionId,
) -> Result<()> {
    update_doc::<InboxState, _>(tx, inbox_doc(), conversation_id, |state| {
        if let Some(index) = state.items.iter().position(|item| item.id == id) {
            state.items.remove(index);
        }
    })
    .await
}

/// Withdraw every queued input of a conversation, as `Conversation::abort` and abort cascades do: each settles
/// `unanswered` with `aborted` and leaves the inbox; queued writes stay for later placement.
pub async fn withdraw_queued_inputs(tx: &Tx, conversation_id: ConversationId) -> Result<()> {
    let withdrawn = update_doc::<InboxState, _>(tx, inbox_doc(), conversation_id, |state| {
        let mut withdrawn = Vec::new();
        for index in (0..state.items.len()).rev() {
            if state.items[index].mode == InboxMode::Write {
                continue;
            }
            withdrawn.push(state.items.remove(index).id);
        }
        withdrawn
    })
    .await?;
    for id in withdrawn {
        tx.settle_submission(
            id,
            SubmissionSettlement::Unanswered {
                reason: "aborted".to_owned(),
                detail: None,
            },
        )?;
    }
    Ok(())
}
