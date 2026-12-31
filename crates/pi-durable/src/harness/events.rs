//! Agent events: one conversation's presentation changes as batches of events, one per commit. Port of
//! `harness/events.ts` (experimental in the TypeScript package too).
//!
//! Events are `serde_json::Value`s with the TypeScript shapes (`type` discriminator, camelCase fields): `snapshot`,
//! `run_start`, `run_end`, `turn_start`, `turn_end`, `message_start`, `message_update` (with `changes`),
//! `message_end`, `tool_execution_start|update|end`, `inbox_update`, `submission`, `auto_retry_start|end`,
//! `deferred_poll`, `entry_appended`, `agent_changed`, `usage_changed`, `task_failed`, `compaction_start|end`.
//! Tool events carry `toolCallId`, `toolName`, optional `taskId`, and for nested calls `parentToolCallId` and
//! `parentTaskId`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::FutureExt;
use parking_lot::Mutex;
use pi_chord::context::Context;
use pi_chord::delta::{Op, Seg};
use serde_json::{json, Map, Value};

use super::agent::agent_doc;
use super::tool::nested_call_doc;
use super::usage::usage_doc;
use super::util::scan_all;
use super::view::{govern_watch, ConversationViews, ViewObserver};
use crate::error::{Error, Result};
use crate::ids::{ConversationId, TaskId};
use crate::session::observation::WatchCore;
use crate::session::CommittedWatch;
use crate::types::{
    CommitChange, CommitPublication, DocumentCommitChange, TaskQuery, TaskRecord, TaskState,
    TaskStatus, WatchEnd,
};

/// One agent event.
pub type AgentEvent = Value;

/// Serialized stream of one conversation's event batches, one per commit.
pub struct AgentEventStream {
    /// The `snapshot` event at attachment.
    pub snapshot: Value,
    watch: CommittedWatch,
}

impl AgentEventStream {
    /// Start delivering batches to `listener`, one at a time in commit order. A listener error ends the stream.
    pub fn start(
        &self,
        listener: impl Fn(Vec<AgentEvent>, Context) -> BoxFuture<'static, Result<()>>
            + Send
            + Sync
            + 'static,
    ) -> Result<()> {
        self.watch.start(move |value, _ops, context| {
            let events = value
                .and_then(|value| value.as_array().cloned())
                .unwrap_or_default();
            listener(events, context)
        })
    }

    /// Stop the stream and return how it ended.
    pub async fn stop(&self) -> WatchEnd {
        self.watch.stop().await
    }

    /// Settles when the stream ends.
    pub async fn closed(&self) -> WatchEnd {
        self.watch.closed().await
    }
}

#[derive(Clone)]
struct EventObserver {
    conversation_id: ConversationId,
    core: Arc<WatchCore>,
    held: Arc<Mutex<HashSet<TaskId>>>,
    current: Arc<Mutex<Arc<Value>>>,
    snapshot: Arc<Value>,
}

impl ViewObserver for EventObserver {
    fn publication(
        &self,
        before: &Arc<Value>,
        after: &Arc<Value>,
        ops: &[Op],
        publication: &CommitPublication,
        context: &Context,
    ) {
        *self.current.lock() = after.clone();
        let events = translate(
            self.conversation_id,
            before,
            after,
            ops,
            publication,
            &mut self.held.lock(),
        );
        if !events.is_empty() {
            self.core
                .advance(Some(Arc::new(Value::Array(events))), Vec::new(), context);
        }
    }

    fn close_session(&self, failure: Option<Error>) {
        self.core.close_session(failure);
    }
}

/// Attach to one conversation's agent events. The snapshot and the registration for later commits are captured
/// atomically on the Session line; overflow replaces undelivered batches with one snapshot.
pub async fn watch_events(
    views: &ConversationViews,
    conversation_id: ConversationId,
    context: &Context,
) -> Result<AgentEventStream> {
    let report_views = views.clone();
    let (observer, _) = views
        .attach(
            conversation_id,
            context,
            move |line, context| {
                // Generations whose held outcome already ended their turn, read on the line with the snapshot.
                async move {
                    let query = TaskQuery {
                        conversation_id: Some(conversation_id),
                        kind: Some("pi.generation".to_owned()),
                        status: Some(TaskStatus::Completing),
                        ..Default::default()
                    };
                    let completing = scan_all(|cursor| {
                        let query = query.clone();
                        let line = line.clone();
                        let context = context.clone();
                        async move {
                            line.storage()
                                .scan_tasks(&query, 100, cursor.as_ref(), &context)
                                .await
                        }
                    })
                    .await?;
                    Ok(completing
                        .into_iter()
                        .map(|record| record.id)
                        .collect::<HashSet<TaskId>>())
                }
                .boxed()
            },
            move |initial, detach, held| {
                let snapshot = Arc::new(snapshot_of(&initial));
                let current = Arc::new(Mutex::new(initial));
                let replace_current = current.clone();
                let core = WatchCore::new(
                    Arc::new(Value::Array(Vec::new())),
                    Box::new(move || detach()),
                    Arc::new(move |error| report_views.report(error)),
                    // An overflow delivers a snapshot of the newest view instead of the undelivered batches.
                    Some(Arc::new(move || {
                        Some(Arc::new(Value::Array(vec![snapshot_of(
                            &replace_current.lock(),
                        )])))
                    })),
                );
                EventObserver {
                    conversation_id,
                    core,
                    held: Arc::new(Mutex::new(held)),
                    current,
                    snapshot,
                }
            },
        )
        .await?;
    let watch = CommittedWatch::new(observer.core.clone());
    // Like a watch, the acquisition context governs the stream's lifetime.
    govern_watch(&watch, context)?;
    Ok(AgentEventStream {
        snapshot: (*observer.snapshot).clone(),
        watch,
    })
}

/// The typed parts of a view the events read.
struct Parts<'a> {
    live: &'a Value,
    inbox: Option<&'a Value>,
    agent: Option<&'a Value>,
    usage: Option<&'a Value>,
}

static EMPTY_OBJECT: std::sync::LazyLock<Value> =
    std::sync::LazyLock::new(|| Value::Object(Map::new()));

fn parts(view: &Value) -> Parts<'_> {
    let docs = &view["docs"];
    Parts {
        live: docs.get("pi.live").unwrap_or(&EMPTY_OBJECT),
        inbox: docs.get("pi.inbox"),
        agent: docs.get("pi.agent"),
        usage: docs.get("pi.usage"),
    }
}

fn initial(token: &crate::documents::DocToken) -> Value {
    Value::Object(token.definition.initial(None).unwrap_or_default())
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn snapshot_of(view: &Value) -> Value {
    let Parts {
        live,
        inbox,
        agent,
        usage,
    } = parts(view);
    let mut snapshot = Map::new();
    snapshot.insert("type".into(), json!("snapshot"));
    snapshot.insert("entries".into(), view["entries"].clone());
    if let Some(run) = live.get("run") {
        snapshot.insert("run".into(), json!({ "inputs": run["inputs"] }));
    }
    if let Some(generation) = live.get("generation") {
        snapshot.insert("generation".into(), generation.clone());
    }
    snapshot.insert("tools".into(), Value::Array(array(live, "tools").to_vec()));
    snapshot.insert(
        "nestedTools".into(),
        Value::Array(array(live, "nestedTools").to_vec()),
    );
    snapshot.insert(
        "compactions".into(),
        Value::Array(array(live, "compactions").to_vec()),
    );
    if let Some(failure) = live.get("compactionFailure") {
        snapshot.insert("compactionFailure".into(), failure.clone());
    }
    snapshot.insert("inbox".into(), queued(inbox));
    snapshot.insert(
        "agent".into(),
        agent.cloned().unwrap_or_else(|| initial(agent_doc())),
    );
    snapshot.insert(
        "usage".into(),
        usage.cloned().unwrap_or_else(|| initial(usage_doc())),
    );
    Value::Object(snapshot)
}

fn queued(inbox: Option<&Value>) -> Value {
    Value::Array(
        inbox
            .map(|inbox| array(inbox, "items"))
            .unwrap_or(&[])
            .iter()
            .map(|item| json!({ "id": item["id"], "mode": item["mode"] }))
            .collect(),
    )
}

/// The tool result for `call_id` among `entries`.
fn result_of<'a>(entries: &[&'a Value], call_id: &str) -> Option<&'a Value> {
    entries.iter().copied().find(|entry| {
        let message = entry["model"].get(0);
        message.is_some_and(|message| {
            message["role"] == "toolResult" && message["toolCallId"] == call_id
        })
    })
}

fn is_nested(slot: &Value) -> bool {
    slot.get("parentCallId").is_some()
}

/// The identifying fields of a slot's tool events.
fn call_of(slot: &Value) -> Map<String, Value> {
    let mut call = Map::new();
    call.insert("toolCallId".into(), slot["callId"].clone());
    call.insert("toolName".into(), slot["name"].clone());
    if let Some(task_id) = slot.get("taskId") {
        call.insert("taskId".into(), task_id.clone());
    }
    if is_nested(slot) {
        call.insert("parentToolCallId".into(), slot["parentCallId"].clone());
        call.insert("parentTaskId".into(), slot["parentTaskId"].clone());
    }
    call
}

fn event(kind: &str, call: Map<String, Value>, fields: Map<String, Value>) -> Value {
    let mut event = Map::new();
    event.insert("type".into(), json!(kind));
    event.extend(call);
    event.extend(fields);
    Value::Object(event)
}

fn fields(pairs: impl IntoIterator<Item = (&'static str, Value)>) -> Map<String, Value> {
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

fn status_of(slot: &Value) -> &str {
    slot["status"].as_str().unwrap_or("")
}

fn task_id_of(value: &Value) -> Option<TaskId> {
    value.as_u64().map(TaskId)
}

/// Every event one publication causes, in order: tool starts, the in-flight message, tool updates, retry and deferred
/// state, tool ends, entries, compaction ends, task failures, turn and run ends, submissions, document state, then what
/// began.
fn translate(
    conversation_id: ConversationId,
    before: &Value,
    after: &Value,
    view_ops: &[Op],
    publication: &CommitPublication,
    held: &mut HashSet<TaskId>,
) -> Vec<AgentEvent> {
    let mut entries: Vec<Value> = Vec::new();
    let mut tasks: Vec<(TaskId, &TaskRecord)> = Vec::new();
    let mut submissions: Vec<&crate::types::SubmissionRecord> = Vec::new();
    // Nested results this commit stored, by nested task ID; read now, since the caller's documents may retire next.
    let mut nested_results: HashMap<TaskId, Value> = HashMap::new();
    for change in &publication.changes {
        match change {
            CommitChange::Document(DocumentCommitChange::Document {
                record,
                conversation_id: owner,
                value: Some(value),
                ..
            }) if record.kind == nested_call_doc().definition.kind
                && *owner == Some(conversation_id) =>
            {
                if let (Some(task_id), Some(result)) = (
                    value.get("taskId").and_then(task_id_of),
                    value.get("result"),
                ) {
                    nested_results.insert(task_id, result.clone());
                }
            }
            CommitChange::Entry(entry) if entry.conversation_id == conversation_id => {
                entries.push(serde_json::to_value(entry).unwrap_or(Value::Null));
            }
            CommitChange::Task(task) if task.conversation_id == conversation_id => {
                match tasks.iter_mut().find(|(id, _)| *id == task.id) {
                    Some(slot) => slot.1 = task,
                    None => tasks.push((task.id, task)),
                }
            }
            CommitChange::Submission(record) if record.conversation_id == conversation_id => {
                submissions.push(record)
            }
            _ => {}
        }
    }
    if view_ops.is_empty() && entries.is_empty() && tasks.is_empty() && submissions.is_empty() {
        return Vec::new();
    }
    // Entries are appended in ID order; submission records are published in the order the commit first touched them.
    submissions.sort_by_key(|record| record.id);
    let was = parts(before);
    let now = parts(after);
    let mut events: Vec<Value> = Vec::new();
    let task_of = |id: TaskId| {
        tasks
            .iter()
            .find(|(candidate, _)| *candidate == id)
            .map(|(_, task)| *task)
    };

    // Progress: tool starts, the in-flight message, tool updates, retry and deferred state.
    let slots_before: Vec<&Value> = array(was.live, "tools").iter().collect();
    let slots: Vec<&Value> = array(now.live, "tools").iter().collect();
    let nested_before: Vec<&Value> = array(was.live, "nestedTools").iter().collect();
    let nested: Vec<&Value> = array(now.live, "nestedTools").iter().collect();
    let slot_before = |slot: &Value| {
        slots_before
            .iter()
            .copied()
            .find(|candidate| candidate["callId"] == slot["callId"])
    };
    let nested_prev = |slot: &Value| {
        nested_before
            .iter()
            .copied()
            .find(|candidate| candidate["taskId"] == slot["taskId"])
    };
    for slot in slots.iter().chain(nested.iter()).copied() {
        let previous = if is_nested(slot) {
            nested_prev(slot)
        } else {
            slot_before(slot)
        };
        if status_of(slot) != "running"
            || previous.is_some_and(|previous| status_of(previous) == "running")
        {
            continue;
        }
        // A nested slot carries the arguments the call runs with; a model-issued call's are in its intent checkpoint.
        let args = if is_nested(slot) {
            slot.get("arguments").cloned().unwrap_or(Value::Null)
        } else {
            let checkpoint = slot
                .get("taskId")
                .and_then(task_id_of)
                .and_then(task_of)
                .and_then(|task| match &task.state {
                    TaskState::Pending { checkpoint }
                    | TaskState::Running { checkpoint }
                    | TaskState::Waiting { checkpoint, .. } => Some(checkpoint),
                    _ => None,
                });
            checkpoint
                .and_then(|checkpoint| checkpoint.get("arguments").cloned())
                .unwrap_or_else(|| json!({}))
        };
        events.push(event(
            "tool_execution_start",
            call_of(slot),
            fields([("args", args)]),
        ));
    }
    let partial_before = was.live["generation"].get("message");
    let partial = now.live["generation"].get("message");
    match (partial, partial_before) {
        (Some(partial), None) => {
            events.push(json!({ "type": "message_start", "message": partial }))
        }
        (Some(partial), Some(previous)) if partial != previous => events.push(json!({
            "type": "message_update",
            "usage": partial["usage"],
            "changes": message_changes(view_ops, partial),
        })),
        _ => {}
    }
    for (index, slot) in slots.iter().copied().enumerate() {
        let Some(previous) = slot_before(slot) else {
            continue;
        };
        if status_of(slot) != "running" || status_of(previous) != "running" {
            continue;
        }
        if let Some(update) = tool_update(view_ops, "tools", index, slot, previous) {
            events.push(event("tool_execution_update", call_of(slot), update));
        }
    }
    for (index, slot) in nested.iter().copied().enumerate() {
        let Some(previous) = nested_prev(slot) else {
            continue;
        };
        if status_of(slot) != "running" || status_of(previous) != "running" {
            continue;
        }
        if let Some(update) = tool_update(view_ops, "nestedTools", index, slot, previous) {
            events.push(event("tool_execution_update", call_of(slot), update));
        }
    }
    let generation = now.live.get("generation");
    let generation_before = was.live.get("generation");
    let retry = generation.and_then(|generation| generation.get("retry"));
    let retry_before = generation_before.and_then(|generation| generation.get("retry"));
    if let (Some(retry), None) = (retry, retry_before) {
        events.push(json!({
            "type": "auto_retry_start",
            "attempt": generation.map(|generation| &generation["attempt"]),
            "at": retry["at"],
            "errorMessage": retry["error"],
        }));
    }
    if let (Some(_), None) = (retry_before, retry) {
        events.push(json!({ "type": "auto_retry_end", "attempt": generation_before.map(|generation| &generation["attempt"]) }));
    }
    let deferred = generation.and_then(|generation| generation.get("deferred"));
    let deferred_before = generation_before.and_then(|generation| generation.get("deferred"));
    if let Some(deferred) = deferred {
        if deferred.get("pollAt") != deferred_before.and_then(|before| before.get("pollAt")) {
            events.push(json!({ "type": "deferred_poll", "pollAt": deferred["pollAt"] }));
        }
    }

    // Tools that end in this commit: a slot that becomes done, one created done (a call not offered), or an unfinished
    // one that vanishes because its run ended. A done slot that vanishes ended earlier.
    let entry_refs: Vec<&Value> = entries.iter().collect();
    let mut tool_ends: Vec<(Value, Option<u64>)> = Vec::new();
    let mut end_tool = |slot: &Value, entry_id: Option<u64>| {
        let mut fields = Map::new();
        if let Some(entry) = entry_id.and_then(|id| {
            entry_refs
                .iter()
                .copied()
                .find(|entry| entry["id"].as_u64() == Some(id))
        }) {
            fields.insert("entry".into(), entry.clone());
        }
        tool_ends.push((
            event("tool_execution_end", call_of(slot), fields),
            entry_id.filter(|id| {
                entry_refs
                    .iter()
                    .any(|entry| entry["id"].as_u64() == Some(*id))
            }),
        ));
    };
    for previous in &slots_before {
        if status_of(previous) == "done" {
            continue;
        }
        match slots
            .iter()
            .copied()
            .find(|candidate| candidate["callId"] == previous["callId"])
        {
            Some(slot) if status_of(slot) == "done" => end_tool(slot, slot["entry"].as_u64()),
            // A slot whose run ended in this commit may have had its result appended with it, as for unstarted calls.
            None => {
                let id = previous["callId"]
                    .as_str()
                    .and_then(|call_id| result_of(&entry_refs, call_id))
                    .and_then(|entry| entry["id"].as_u64());
                end_tool(previous, id);
            }
            Some(_) => {}
        }
    }
    for slot in &slots {
        if status_of(slot) == "done" && slot_before(slot).is_none() {
            end_tool(slot, slot["entry"].as_u64());
        }
    }
    // Nested calls that end in this commit, the same way, children before the calls that made them: the lists hold
    // parents first, so walk them backwards.
    let end_nested = |events: &mut Vec<Value>, slot: &Value| {
        let mut fields = Map::new();
        if let Some(result) = slot
            .get("taskId")
            .and_then(task_id_of)
            .and_then(|id| nested_results.get(&id))
        {
            fields.insert("result".into(), result.clone());
        }
        events.push(event("tool_execution_end", call_of(slot), fields));
    };
    for previous in nested_before.iter().rev() {
        if status_of(previous) == "done" {
            continue;
        }
        let slot = nested
            .iter()
            .copied()
            .find(|candidate| candidate["taskId"] == previous["taskId"]);
        match slot {
            Some(slot) if status_of(slot) == "done" => end_nested(&mut events, slot),
            None => end_nested(&mut events, previous),
            Some(_) => {}
        }
    }
    for slot in nested.iter().rev() {
        if status_of(slot) == "done" && nested_prev(slot).is_none() {
            end_nested(&mut events, slot);
        }
    }

    // Entries in append order; a tool's end directly precedes its result's message, as in the coding agent.
    let mut assistant_appended = false;
    for entry in &entries {
        for (end, id) in &tool_ends {
            if *id == entry["id"].as_u64() && id.is_some() {
                events.push(end.clone());
            }
        }
        let Some(message) = entry["model"].get(0) else {
            events.push(json!({ "type": "entry_appended", "entry": entry }));
            continue;
        };
        // A streamed answer already started with its first partial.
        let is_assistant = message["role"] == "assistant";
        let streamed = is_assistant && partial_before.is_some() && !assistant_appended;
        if is_assistant {
            assistant_appended = true;
        }
        if !streamed {
            events.push(json!({ "type": "message_start", "message": message }));
        }
        events.push(json!({ "type": "message_end", "entry": entry }));
    }
    // Ends without a result entry: a faulted or orphaned tool, or one whose run ended.
    for (end, id) in &tool_ends {
        if id.is_none() {
            events.push(end.clone());
        }
    }

    // Compaction ends, task failures, then turn and run ends.
    let compactions_before = array(was.live, "compactions");
    let compactions = array(now.live, "compactions");
    let failure = now.live.get("compactionFailure");
    for status in compactions_before {
        if !compactions
            .iter()
            .any(|candidate| candidate["taskId"] == status["taskId"])
        {
            let mut end = json!({ "type": "compaction_end", "taskId": status["taskId"], "reason": status["reason"] });
            if let Some(failure) = failure.filter(|failure| failure["taskId"] == status["taskId"]) {
                end["error"] = failure["error"].clone();
            }
            events.push(end);
        }
    }
    // A generation's turn ends when its outcome is committed: at a `completing` hold or at terminal, whichever comes
    // first, so a successor created at the hold starts after it.
    let mut turn_ended = false;
    for (_, task) in &tasks {
        let status = task.state.status();
        if task.kind == "pi.generation"
            && status == TaskStatus::Completing
            && !held.contains(&task.id)
        {
            held.insert(task.id);
            turn_ended = true;
        }
        let TaskState::Terminal { outcome } = &task.state else {
            continue;
        };
        if task.kind == "pi.generation" && !held.remove(&task.id) {
            turn_ended = true;
        }
        let outcome = serde_json::to_value(outcome).unwrap_or(Value::Null);
        let message = match outcome["status"].as_str() {
            Some("faulted") => Some(outcome["error"]["message"].clone()),
            Some("orphaned") => Some(outcome["reason"].clone()),
            _ => None,
        };
        if let Some(message) = message {
            events.push(json!({ "type": "task_failed", "taskId": task.id, "kind": task.kind, "message": message }));
        }
    }
    if turn_ended {
        events.push(json!({ "type": "turn_end" }));
    }
    let run = now.live.get("run");
    let run_before = was.live.get("run");
    let run_changed =
        run.and_then(|run| run["inputs"].get(0)) != run_before.and_then(|run| run["inputs"].get(0));
    if let (Some(run_before), true) = (run_before, run_changed) {
        events.push(json!({ "type": "run_end", "inputs": run_before["inputs"] }));
    }

    // Submissions, document state, then what began.
    for record in &submissions {
        events.push(json!({ "type": "submission", "record": serde_json::to_value(record).unwrap_or(Value::Null) }));
    }
    if now.inbox != was.inbox {
        events.push(json!({ "type": "inbox_update", "items": queued(now.inbox) }));
    }
    // A retired document reads as its initial value, as in a snapshot.
    if now.agent != was.agent {
        events.push(json!({ "type": "agent_changed", "agent": now.agent.cloned().unwrap_or_else(|| initial(agent_doc())) }));
    }
    if now.usage != was.usage {
        events.push(json!({ "type": "usage_changed", "usage": now.usage.cloned().unwrap_or_else(|| initial(usage_doc())) }));
    }
    for status in compactions {
        if !compactions_before
            .iter()
            .any(|candidate| candidate["taskId"] == status["taskId"])
        {
            events.push(json!({
                "type": "compaction_start",
                "taskId": status["taskId"],
                "reason": status["reason"],
                "blocking": status["blocking"],
            }));
        }
    }
    if let (Some(run), true) = (run, run_changed) {
        events.push(json!({ "type": "run_start", "inputs": run["inputs"] }));
    }
    if let Some(run) = run {
        let run_task = run["taskId"].as_u64().map(TaskId);
        if run["taskId"] != run_before.map_or(Value::Null, |before| before["taskId"].clone())
            && run_task
                .and_then(task_of)
                .is_some_and(|task| task.kind == "pi.generation")
        {
            events.push(json!({ "type": "turn_start" }));
        }
    }
    events
}

fn op_path(op: &Op) -> Vec<Seg> {
    match op {
        Op::Replace(_) => Vec::new(),
        Op::Set(path, _) | Op::Delete(path) | Op::Append(path, _) | Op::Truncate(path, _) => {
            path.to_path()
        }
        Op::Patch { path, .. } | Op::Reorder { path, .. } => path.clone(),
    }
}

fn starts_with(path: &[Seg], prefix: &[Seg]) -> bool {
    prefix.len() <= path.len() && prefix.iter().zip(path).all(|(a, b)| a == b)
}

fn key_path(keys: &[&str]) -> Vec<Seg> {
    keys.iter().map(|key| Seg::key(*key)).collect()
}

/// Translate the view operations on the in-flight message into message changes.
fn message_changes(view_ops: &[Op], message: &Value) -> Value {
    let whole_message = || json!([{ "type": "message", "message": message }]);
    let partial_path = key_path(&["docs", "pi.live", "generation", "message"]);
    let mut changes: Vec<Value> = Vec::new();
    // A block sent whole already holds every later change to it in this batch.
    let mut whole: HashSet<u64> = HashSet::new();
    for op in view_ops {
        let path = op_path(op);
        if !starts_with(&path, &partial_path) {
            // The whole message or generation was replaced.
            if starts_with(&partial_path, &path) {
                return whole_message();
            }
            continue;
        }
        let rest = &path[partial_path.len()..];
        if rest.first().and_then(Seg::as_key) == Some("usage") {
            continue;
        }
        if rest.first().and_then(Seg::as_key) != Some("content") {
            return whole_message();
        }
        if rest.len() == 1 {
            let Op::Patch {
                index,
                remove: 0,
                items,
                ..
            } = op
            else {
                return whole_message();
            };
            for (offset, block) in items.iter().enumerate() {
                let kind = match block["type"].as_str() {
                    Some("text") => "text_start",
                    Some("thinking") => "thinking_start",
                    _ => "toolcall_start",
                };
                changes.push(
                    json!({ "type": kind, "contentIndex": index + offset as u64, "block": block }),
                );
            }
            continue;
        }
        let content_index = rest[1].as_index().unwrap_or(0);
        let field = rest.get(2).and_then(Seg::as_key);
        if whole.contains(&content_index) {
            continue;
        }
        match op {
            Op::Append(_, delta)
                if rest.len() == 3 && matches!(field, Some("text") | Some("thinking")) =>
            {
                let kind = if field == Some("text") {
                    "text_delta"
                } else {
                    "thinking_delta"
                };
                changes
                    .push(json!({ "type": kind, "contentIndex": content_index, "delta": delta }));
            }
            Op::Append(_, delta) if field == Some("arguments") => {
                let sub: Vec<Value> = rest[3..].iter().map(Seg::to_json).collect();
                changes.push(json!({ "type": "toolcall_delta", "contentIndex": content_index, "path": sub, "delta": delta }));
            }
            _ => {
                whole.insert(content_index);
                changes.push(json!({
                    "type": "block",
                    "contentIndex": content_index,
                    "block": message["content"][content_index as usize],
                }));
            }
        }
    }
    Value::Array(changes)
}

/// Output, details, and diagnostics changes of a running slot at `at` in `pi.live`, from the view operations on it.
fn tool_update(
    view_ops: &[Op],
    list: &str,
    index: usize,
    slot: &Value,
    previous: &Value,
) -> Option<Map<String, Value>> {
    let mut output_path = key_path(&["docs", "pi.live", list]);
    output_path.push(Seg::index(index as u64));
    output_path.push(Seg::key("output"));
    let mut trim_start: u64 = 0;
    let mut append = String::new();
    let mut set = false;
    for op in view_ops {
        if !starts_with(&op_path(op), &output_path) {
            continue;
        }
        match op {
            Op::Truncate(_, count) => trim_start += count,
            Op::Append(_, text) => append.push_str(text),
            _ => set = true,
        }
    }
    let mut update = Map::new();
    if set || (slot.get("output") != previous.get("output") && trim_start == 0 && append.is_empty())
    {
        let text = slot.get("output").cloned().unwrap_or_else(|| json!(""));
        update.insert("output".into(), json!({ "set": text }));
    } else if trim_start > 0 || !append.is_empty() {
        let mut output = Map::new();
        if trim_start > 0 {
            output.insert("trimStart".into(), json!(trim_start));
        }
        if !append.is_empty() {
            output.insert("append".into(), json!(append));
        }
        update.insert("output".into(), Value::Object(output));
    }
    // A safe replay clears a running slot's progress: removed details send `null`, removed diagnostics `[]`.
    if slot.get("details") != previous.get("details") {
        update.insert(
            "details".into(),
            slot.get("details").cloned().unwrap_or(Value::Null),
        );
    }
    if slot.get("diagnostics") != previous.get("diagnostics") {
        update.insert(
            "diagnostics".into(),
            slot.get("diagnostics")
                .cloned()
                .unwrap_or_else(|| json!([])),
        );
    }
    if update.is_empty() {
        None
    } else {
        Some(update)
    }
}
