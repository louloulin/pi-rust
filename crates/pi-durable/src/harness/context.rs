//! Derivation of the active transcript and model context. Port of `harness/context.ts`.

use std::collections::{HashMap, HashSet};

use futures::FutureExt;
use pi_chord::context::Context;
use serde_json::{json, Value};

use super::messages::{role, stop_reason, timestamp, tool_calls};
use super::types::ContextView;
use crate::entries::SYSTEM_ENTRY_KIND;
use crate::error::{Error, Result};
use crate::ids::{ConversationId, EntryId};
use crate::session::Session;
use crate::types::{ContextEdit, ContextEditAction, Cursor, EntryQuery, EntryRecord, Storage};

const SCAN_PAGE_SIZE: usize = 256;
const MISSING_RESULT_TEXT: &str =
    "Tool result unavailable: history ends before this call completed.";

fn excluded_stop_reason(message: &Value) -> bool {
    role(message) == "assistant" && matches!(stop_reason(message), "aborted" | "error" | "deferred")
}

/// Head marker and newest visible entry that fix one committed context range.
#[derive(Clone, Debug)]
pub struct ContextBounds {
    /// The newest applicable head marker.
    pub head: Option<EntryRecord>,
    /// The newest visible entry of the range.
    pub tail: EntryId,
}

/// Capture the bounds of the current context, or of the context cut off at the visible entry `at`, with two O(1)
/// reads. Run this on the Session line; entries at or below the tail are immutable, so [`derive_context`] can then
/// scan them off the line.
pub async fn capture_context_bounds(
    storage: &dyn Storage,
    conversation_id: ConversationId,
    context: &Context,
    at: Option<EntryId>,
) -> Result<Option<ContextBounds>> {
    let tail = match at {
        None => {
            let page = storage
                .scan_entries(&EntryQuery::new(conversation_id), 1, None, context)
                .await?;
            match page.items.first() {
                Some(entry) => entry.id,
                None => return Ok(None),
            }
        }
        Some(at) => {
            if storage
                .visible_entry(conversation_id, at, context)
                .await?
                .is_none()
            {
                return Err(Error::msg(format!(
                    "Entry {at} is not visible from conversation {conversation_id}"
                )));
            }
            at
        }
    };
    let head = storage
        .find_latest_head_marker(conversation_id, Some(tail), context)
        .await?;
    Ok(Some(ContextBounds { head, tail }))
}

/// A baseline's system message: `Unknown` while a later entry may be one, `Absent` when the range cannot have one.
#[derive(Clone, Debug, PartialEq)]
enum Baseline {
    Unknown,
    Absent,
    Message(Value),
}

/// One context read: the visible entries it scanned, from the head marker's head, or transcript start, through
/// `bounds.tail`, oldest first, and the view derived from them.
#[derive(Clone, Debug)]
pub struct ContextRange {
    /// The bounds.
    pub bounds: ContextBounds,
    entries: Vec<EntryRecord>,
    view: ContextView,
    edited: HashSet<EntryId>,
    settled: Vec<Value>,
    open: Vec<Value>,
    baseline: Baseline,
}

/// `read_context` that reuses `previous`, an earlier range of the same conversation: with the same head marker, only
/// entries after its tail are scanned. Returns the view and the range to pass to the next read.
pub async fn read_context_from(
    session: &Session,
    conversation_id: ConversationId,
    context: &Context,
    at: Option<EntryId>,
    previous: Option<&ContextRange>,
) -> Result<(ContextView, Option<ContextRange>)> {
    let bounds = capture_on_line(session, conversation_id, context, at).await?;
    let Some(bounds) = bounds else {
        return Ok((ContextView::default(), None));
    };
    let storage = session.storage();
    let range = match previous {
        Some(previous)
            if previous.bounds.head.as_ref().map(|head| head.id)
                == bounds.head.as_ref().map(|head| head.id) =>
        {
            if bounds.tail == previous.bounds.tail {
                previous.clone()
            } else if bounds.tail < previous.bounds.tail {
                let kept = previous
                    .entries
                    .iter()
                    .filter(|entry| entry.id <= bounds.tail)
                    .cloned()
                    .collect();
                derive_range(bounds, kept)
            } else {
                let min = EntryId(previous.bounds.tail.0 + 1);
                let added = scan_range(
                    storage,
                    conversation_id,
                    Some(min),
                    Some(bounds.tail),
                    context,
                )
                .await?;
                extend_range(previous, bounds, added)
            }
        }
        _ => {
            let scanned = scan_range(
                storage,
                conversation_id,
                range_min(&bounds),
                Some(bounds.tail),
                context,
            )
            .await?;
            derive_range(bounds, scanned)
        }
    };
    Ok((range.view.clone(), Some(range)))
}

async fn capture_on_line(
    session: &Session,
    conversation_id: ConversationId,
    context: &Context,
    at: Option<EntryId>,
) -> Result<Option<ContextBounds>> {
    let context = context.clone();
    session
        .read_on_line(move |line| {
            async move { capture_context_bounds(line.storage(), conversation_id, &context, at).await }.boxed()
        })
        .await
}

/// Committed context of one conversation: bounds captured on the Session line, entries derived off it.
pub async fn read_context(
    session: &Session,
    conversation_id: ConversationId,
    context: &Context,
    at: Option<EntryId>,
) -> Result<ContextView> {
    let bounds = capture_on_line(session, conversation_id, context, at).await?;
    derive_context(session.storage(), conversation_id, bounds.as_ref(), context).await
}

/// Derive the active transcript and model context of one conversation within captured bounds.
///
/// H = newest visible head marker; the range runs from `H.head` (or transcript start) through the tail. Per target,
/// the newest edit in the range wins. Context entries are H followed by the range's non-head entries.
pub async fn derive_context(
    storage: &dyn Storage,
    conversation_id: ConversationId,
    bounds: Option<&ContextBounds>,
    context: &Context,
) -> Result<ContextView> {
    let Some(bounds) = bounds else {
        return Ok(ContextView::default());
    };
    let entries = scan_range(
        storage,
        conversation_id,
        range_min(bounds),
        Some(bounds.tail),
        context,
    )
    .await?;
    Ok(derive_range(bounds.clone(), entries).view)
}

fn derive_range(bounds: ContextBounds, entries: Vec<EntryRecord>) -> ContextRange {
    let mut edits: HashMap<EntryId, ContextEdit> = HashMap::new();
    // Edits of every entry in the range count, including older head markers that `select_active` drops.
    for entry in &entries {
        for edit in entry.edits.iter().flatten() {
            edits.insert(edit.target, edit.clone());
        }
    }
    let active = select_active(bounds.head.as_ref(), &entries);
    let contributions: Vec<Vec<Value>> = active
        .iter()
        .map(|entry| contribute(entry, edits.get(&entry.id)))
        .collect();
    let flat: Vec<Value> = contributions.iter().flatten().cloned().collect();
    let (settled, open) = settle(Vec::new(), flat);
    let baseline = find_baseline(bounds.head.as_ref(), &active);
    let mut ordered = settled.clone();
    ordered.extend(order_tool_results(&open));
    let messages = lead_with_system(ordered, &baseline);
    let view = ContextView {
        head: bounds.head.clone(),
        entries: active,
        contributions,
        messages,
    };
    ContextRange {
        bounds,
        entries,
        view,
        edited: edits.keys().copied().collect(),
        settled,
        open,
        baseline,
    }
}

/// `previous` extended by the entries `added` after its tail under the same head marker: only their contributions and
/// the open messages are derived. An added edit can change an earlier entry, so it derives the whole range again.
fn extend_range(
    previous: &ContextRange,
    bounds: ContextBounds,
    added: Vec<EntryRecord>,
) -> ContextRange {
    let mut entries = previous.entries.clone();
    entries.extend(added.iter().cloned());
    if added.iter().any(|entry| {
        entry.edits.is_some() || entry.head.is_some() || previous.edited.contains(&entry.id)
    }) {
        return derive_range(bounds, entries);
    }
    let contributions: Vec<Vec<Value>> =
        added.iter().map(|entry| contribute(entry, None)).collect();
    let mut open_input = previous.open.clone();
    open_input.extend(contributions.iter().flatten().cloned());
    let (settled, open) = settle(previous.settled.clone(), open_input);
    let baseline = if previous.baseline != Baseline::Unknown {
        previous.baseline.clone()
    } else {
        find_baseline(bounds.head.as_ref(), &added)
    };
    let mut ordered = settled.clone();
    ordered.extend(order_tool_results(&open));
    let mut view_entries = previous.view.entries.clone();
    view_entries.extend(added);
    let mut view_contributions = previous.view.contributions.clone();
    view_contributions.extend(contributions);
    let view = ContextView {
        head: bounds.head.clone(),
        entries: view_entries,
        contributions: view_contributions,
        messages: lead_with_system(ordered, &baseline),
    };
    ContextRange {
        bounds,
        entries,
        view,
        edited: previous.edited.clone(),
        settled,
        open,
        baseline,
    }
}

/// The baseline among `entries`, oldest first: the system message of the first `pi.system` entry after the head
/// marker, or of the transcript without one, when generation wrote it with every section and tool in effect.
fn find_baseline(head: Option<&EntryRecord>, entries: &[EntryRecord]) -> Baseline {
    for entry in entries {
        if head.is_some_and(|head| entry.id <= head.id) {
            continue;
        }
        if entry.kind == SYSTEM_ENTRY_KIND {
            return match entry
                .model
                .iter()
                .flatten()
                .find(|message| role(message) == "system")
            {
                Some(message) => Baseline::Message(message.clone()),
                None => Baseline::Absent,
            };
        }
        if head.is_none() && carries_system_message(entry) {
            return Baseline::Absent;
        }
    }
    Baseline::Unknown
}

/// Whether an entry's own messages, or the replacement messages of its edits, include a system message.
fn carries_system_message(entry: &EntryRecord) -> bool {
    let is_system = |message: &Value| role(message) == "system";
    entry.model.iter().flatten().any(is_system)
        || entry.edits.iter().flatten().any(|edit| {
            edit.action == ContextEditAction::Replace
                && edit.messages.iter().flatten().any(is_system)
        })
}

/// Move the first system message to the front when only user messages precede it, or when it is the baseline's.
fn lead_with_system(messages: Vec<Value>, baseline: &Baseline) -> Vec<Value> {
    let Some(index) = messages
        .iter()
        .position(|message| role(message) == "system")
    else {
        return messages;
    };
    if index == 0 {
        return messages;
    }
    let is_baseline = matches!(baseline, Baseline::Message(message) if *message == messages[index]);
    if !is_baseline
        && messages[..index]
            .iter()
            .any(|message| role(message) != "user")
    {
        return messages;
    }
    let mut result = Vec::with_capacity(messages.len());
    result.push(messages[index].clone());
    result.extend(messages[..index].iter().cloned());
    result.extend(messages[index + 1..].iter().cloned());
    result
}

/// One active entry's model messages after its edit and excluded stop reasons, before tool result ordering.
fn contribute(entry: &EntryRecord, edit: Option<&ContextEdit>) -> Vec<Value> {
    let contributed: Vec<Value> = match edit {
        Some(edit) if edit.action == ContextEditAction::Omit => return Vec::new(),
        Some(edit) => edit.messages.clone().unwrap_or_default(),
        None => entry.model.clone().unwrap_or_default(),
    };
    contributed
        .into_iter()
        .filter(|message| !excluded_stop_reason(message))
        .collect()
}

/// Move the ordered messages before the last assistant message of `open` to `settled`.
fn settle(mut settled: Vec<Value>, open: Vec<Value>) -> (Vec<Value>, Vec<Value>) {
    let last = open
        .iter()
        .rposition(|message| role(message) == "assistant");
    match last {
        Some(last) if last > 0 => {
            settled.extend(order_tool_results(&open[..last]));
            (settled, open[last..].to_vec())
        }
        _ => (settled, open),
    }
}

/// The raw active entries within captured bounds, without deriving model context.
pub async fn active_entries(
    storage: &dyn Storage,
    conversation_id: ConversationId,
    bounds: Option<&ContextBounds>,
    context: &Context,
) -> Result<Vec<EntryRecord>> {
    let Some(bounds) = bounds else {
        return Ok(Vec::new());
    };
    let entries = scan_range(
        storage,
        conversation_id,
        range_min(bounds),
        Some(bounds.tail),
        context,
    )
    .await?;
    Ok(select_active(bounds.head.as_ref(), &entries))
}

fn range_min(bounds: &ContextBounds) -> Option<EntryId> {
    bounds.head.as_ref().and_then(|head| head.head)
}

/// Visible entries within the range, oldest first.
async fn scan_range(
    storage: &dyn Storage,
    conversation_id: ConversationId,
    min: Option<EntryId>,
    max: Option<EntryId>,
    context: &Context,
) -> Result<Vec<EntryRecord>> {
    let mut entries = Vec::new();
    let mut cursor: Option<Cursor> = None;
    loop {
        let mut query = EntryQuery::new(conversation_id);
        query.min_entry_id = min;
        query.max_entry_id = max;
        let page = storage
            .scan_entries(&query, SCAN_PAGE_SIZE, cursor.as_ref(), context)
            .await?;
        entries.extend(page.items);
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    entries.reverse();
    Ok(entries)
}

/// The head marker followed by the range's non-head entries, or the whole range without a marker.
fn select_active(head: Option<&EntryRecord>, range: &[EntryRecord]) -> Vec<EntryRecord> {
    match head {
        None => range.to_vec(),
        Some(head) => {
            let mut active = vec![head.clone()];
            active.extend(range.iter().filter(|entry| entry.head.is_none()).cloned());
            active
        }
    }
}

/// Place each assistant's tool results directly after it in call order. Results are taken from the messages before
/// the next assistant; a missing result is synthesized and unmatched results are dropped.
pub fn order_tool_results(messages: &[Value]) -> Vec<Value> {
    let mut ordered = Vec::with_capacity(messages.len());
    for (index, message) in messages.iter().enumerate() {
        if role(message) == "toolResult" {
            continue;
        }
        ordered.push(message.clone());
        if role(message) != "assistant" {
            continue;
        }
        let calls = tool_calls(message);
        if calls.is_empty() {
            continue;
        }
        let mut results: HashMap<String, usize> = HashMap::new();
        for (next, candidate) in messages.iter().enumerate().skip(index + 1) {
            if role(candidate) == "assistant" {
                break;
            }
            if role(candidate) == "toolResult" {
                if let Some(id) = candidate.get("toolCallId").and_then(Value::as_str) {
                    results.entry(id.to_owned()).or_insert(next);
                }
            }
        }
        for call in calls {
            let id = call.get("id").and_then(Value::as_str).unwrap_or("");
            match results.get(id) {
                Some(result_index) => ordered.push(messages[*result_index].clone()),
                None => ordered.push(missing_result(&call, timestamp(message))),
            }
        }
    }
    ordered
}

fn missing_result(call: &Value, timestamp: i64) -> Value {
    json!({
        "role": "toolResult",
        "toolCallId": call.get("id").cloned().unwrap_or(Value::Null),
        "toolName": call.get("name").cloned().unwrap_or(Value::Null),
        "content": [{"type": "text", "text": MISSING_RESULT_TEXT}],
        "isError": true,
        "details": {"reason": "missing_result"},
        "timestamp": timestamp,
    })
}
