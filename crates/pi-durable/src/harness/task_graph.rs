//! The task graph mount: every live task of the Session with its durable status, without checkpoint and outcome
//! payloads. Port of `harness/task-graph.ts`.
//!
//! The graph value is `{ "tasks": { "<taskId>": node } }` (see [`TaskGraph`] for the typed form). It is built on the
//! Session line by its first observer, dropped with its last, and advances from the Session's commit publications.
//! Revisions are `serde_json::Value`s, like the view mounts (see `view.rs`).

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use futures::FutureExt;
use parking_lot::Mutex;
use pi_chord::context::{without_abort_signal, Context};
use pi_chord::delta::{apply_immutable, NonEmptyPath, Op};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::util::{closed_error, scan_all};
use super::view::{govern_watch, Detach, StateObserver, ViewObserver, WatchObserver};
use crate::error::{Error, Result};
use crate::ids::{ConversationId, TaskId};
use crate::session::observation::{StateCore, WatchCore};
use crate::session::{contained, CommittedWatch, DocumentState, Session};
use crate::types::{
    CommitChange, CommitPublication, ConversationQuery, JoinPolicy, TaskQuery, TaskRecord,
    TaskState, TaskStatus,
};

const SCAN_PAGE_SIZE: usize = 256;
const LIVE_STATUSES: [TaskStatus; 4] = [
    TaskStatus::Pending,
    TaskStatus::Running,
    TaskStatus::Waiting,
    TaskStatus::Completing,
];

/// A live task's durable status without its checkpoint and outcome payloads.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum TaskGraphState {
    /// Eligible for scheduling.
    Pending {
        /// Checkpoint phase.
        phase: String,
    },
    /// Reserved by an invocation.
    Running {
        /// Checkpoint phase.
        phase: String,
    },
    /// Parked on other tasks.
    Waiting {
        /// Checkpoint phase.
        phase: String,
        /// Awaited tasks.
        on: Vec<TaskId>,
        /// Join policy.
        policy: JoinPolicy,
    },
    /// Outcome held until its ordinary owned work drains.
    Completing {
        /// The outcome's status (`completed`, `failed`, `aborted`, `faulted`, `orphaned`).
        outcome: String,
    },
}

/// One live task.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskGraphNode {
    /// The task.
    pub id: TaskId,
    /// Task kind.
    pub kind: String,
    /// Owning conversation.
    pub conversation_id: ConversationId,
    /// Owner task; absent for a conversation-owned task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<TaskId>,
    /// Whether the task is a background task.
    pub background: bool,
    /// The durable abort mark.
    pub abort_requested: bool,
    /// Status.
    pub state: TaskGraphState,
    /// Conversations this task owns, in ID order.
    pub conversations: Vec<ConversationId>,
}

/// Every live task of the Session, keyed by decimal task ID.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskGraph {
    /// The live tasks.
    pub tasks: BTreeMap<String, TaskGraphNode>,
}

impl TaskGraph {
    /// Read the typed graph from a mount revision.
    pub fn from_value(value: &Value) -> Result<TaskGraph> {
        Ok(serde_json::from_value(value.clone())?)
    }
}

struct Mount {
    value: Arc<Value>,
    observers: Vec<(u64, Arc<dyn ViewObserver>)>,
}

struct GraphInner {
    session: Session,
    mount: Mutex<Option<Mount>>,
    closed: AtomicBool,
    next_observer: AtomicU64,
}

/// The Harness's task graph mount.
#[derive(Clone)]
pub struct TaskGraphView {
    inner: Arc<GraphInner>,
}

impl TaskGraphView {
    /// Register on `session`'s commit and close notifications.
    pub fn new(session: &Session) -> Result<TaskGraphView> {
        let inner = Arc::new(GraphInner {
            session: session.clone(),
            mount: Mutex::new(None),
            closed: AtomicBool::new(false),
            next_observer: AtomicU64::new(1),
        });
        let on_commit = inner.clone();
        let _ = session.observe_commits(move |publication, context| {
            advance(&on_commit, publication, context)
        })?;
        let on_close = inner.clone();
        let _ = session.subscribe_close(move || {
            on_close.closed.store(true, Ordering::Release);
            let mount = on_close.mount.lock().take();
            let failure = on_close.session.failure();
            for (_, observer) in mount.map(|mount| mount.observers).unwrap_or_default() {
                let failure = failure.clone();
                let session = on_close.session.clone();
                contained(
                    move || observer.close_session(failure),
                    move |error| session.report(&error),
                );
            }
        })?;
        Ok(TaskGraphView { inner })
    }

    /// A disposable read-only state of the graph; its value is the graph JSON (see [`TaskGraph`]).
    pub async fn state(&self, context: &Context) -> Result<DocumentState> {
        let (observer, _) = self
            .attach(context, |value, detach| {
                StateObserver(StateCore::new(value, Box::new(move || detach())))
            })
            .await?;
        Ok(DocumentState::new(observer.0))
    }

    /// A serialized exact-frame watch of the graph; cancelling `context` stops it.
    pub async fn watch(&self, context: &Context) -> Result<CommittedWatch> {
        let session = self.inner.session.clone();
        let (observer, _) = self
            .attach(context, move |value, detach| {
                WatchObserver(WatchCore::new(
                    value,
                    Box::new(move || detach()),
                    Arc::new(move |error| session.report(error)),
                    None,
                ))
            })
            .await?;
        let watch = CommittedWatch::new(observer.0);
        govern_watch(&watch, context)?;
        Ok(watch)
    }

    /// Register an observer created from the current revision, atomically on the Session line.
    async fn attach<O>(
        &self,
        context: &Context,
        create: impl FnOnce(Arc<Value>, Detach) -> O + Send + 'static,
    ) -> Result<(O, Detach)>
    where
        O: ViewObserver + Clone + 'static,
    {
        let inner = self.inner.clone();
        let job_context = context.clone();
        self.inner
            .session
            .read_on_line(move |line| {
                async move {
                    let existing = inner.mount.lock().as_ref().map(|mount| mount.value.clone());
                    let value = match existing {
                        Some(value) => value,
                        None => Arc::new(build(&line, &job_context).await?),
                    };
                    let observer_id = inner.next_observer.fetch_add(1, Ordering::AcqRel);
                    let detach: Detach = {
                        let inner = inner.clone();
                        Arc::new(move || {
                            let mut guard = inner.mount.lock();
                            if let Some(mount) = guard.as_mut() {
                                mount
                                    .observers
                                    .retain(|(candidate, _)| *candidate != observer_id);
                                if mount.observers.is_empty() {
                                    *guard = None;
                                }
                            }
                        })
                    };
                    let observer = create(value.clone(), detach.clone());
                    // Close or cancellation may begin while the mount builds; register nothing then.
                    if inner.closed.load(Ordering::Acquire) {
                        return Err(closed_error(&inner.session));
                    }
                    if let Some(reason) = job_context
                        .abort_signal()
                        .and_then(|signal| signal.reason())
                    {
                        return Err(Error::Aborted(pi_chord::context::AbortError::new(reason)));
                    }
                    let mut guard = inner.mount.lock();
                    let mount = guard.get_or_insert_with(|| Mount {
                        value,
                        observers: Vec::new(),
                    });
                    mount
                        .observers
                        .push((observer_id, Arc::new(observer.clone())));
                    Ok((observer, detach))
                }
                .boxed()
            })
            .await
    }
}

async fn build(line: &crate::session::LineAccess, context: &Context) -> Result<Value> {
    let storage = line.storage();
    let mut records: Vec<TaskRecord> = Vec::new();
    for status in LIVE_STATUSES {
        let query = TaskQuery {
            status: Some(status),
            ..Default::default()
        };
        records.extend(
            scan_all(|cursor| {
                let query = query.clone();
                async move {
                    storage
                        .scan_tasks(&query, SCAN_PAGE_SIZE, cursor.as_ref(), context)
                        .await
                }
            })
            .await?,
        );
    }
    records.sort_by_key(|record| record.id);
    let mut tasks = serde_json::Map::new();
    for record in &records {
        let query = ConversationQuery {
            owner_task_id: Some(record.id),
            ..Default::default()
        };
        let owned = scan_all(|cursor| {
            let query = query.clone();
            async move {
                storage
                    .scan_conversations(&query, SCAN_PAGE_SIZE, cursor.as_ref(), context)
                    .await
            }
        })
        .await?;
        let mut conversations: Vec<ConversationId> =
            owned.iter().map(|conversation| conversation.id).collect();
        conversations.sort();
        tasks.insert(record.id.to_string(), node_of(record, &conversations));
    }
    Ok(json!({ "tasks": Value::Object(tasks) }))
}

/// Derive the mount's operations from one publication, apply them, and hand the revision to every observer.
fn advance(inner: &Arc<GraphInner>, publication: &CommitPublication, context: &Context) {
    let mut guard = inner.mount.lock();
    let Some(mount) = guard.as_mut() else {
        return;
    };
    let mut ops: Vec<Op> = Vec::new();
    // Nodes this publication set or deleted, over the mount's value.
    let mut changed: HashMap<String, Option<Value>> = HashMap::new();
    let node =
        |changed: &HashMap<String, Option<Value>>, value: &Value, key: &str| -> Option<Value> {
            match changed.get(key) {
                Some(node) => node.clone(),
                None => value["tasks"].get(key).cloned(),
            }
        };
    for change in &publication.changes {
        let CommitChange::Task(record) = change else {
            continue;
        };
        let key = record.id.to_string();
        let previous = node(&changed, &mount.value, &key);
        let path = NonEmptyPath::from_keys(&["tasks", &key]);
        if matches!(record.state, TaskState::Terminal { .. }) {
            if previous.is_none() {
                continue;
            }
            ops.push(Op::Delete(path));
            changed.insert(key, None);
            continue;
        }
        let conversations: Vec<ConversationId> = previous
            .as_ref()
            .and_then(|previous| serde_json::from_value(previous["conversations"].clone()).ok())
            .unwrap_or_default();
        let next = node_of(record, &conversations);
        if previous.as_ref() == Some(&next) {
            continue;
        }
        ops.push(Op::Set(path, next.clone()));
        changed.insert(key, Some(next));
    }
    // After the tasks, so a conversation created with its owner task in one commit finds the owner's node. Change order
    // within a publication is unspecified, so each owner's list is sorted again.
    let mut created: Vec<(String, Vec<ConversationId>)> = Vec::new();
    for change in &publication.changes {
        let CommitChange::Conversation(conversation) = change else {
            continue;
        };
        let Some(owner) = &conversation.owner else {
            continue;
        };
        let key = owner.task_id.to_string();
        if node(&changed, &mount.value, &key).is_none() {
            continue;
        }
        match created.iter_mut().find(|(candidate, _)| *candidate == key) {
            Some((_, ids)) => ids.push(conversation.id),
            None => created.push((key, vec![conversation.id])),
        }
    }
    for (key, ids) in created {
        let current = node(&changed, &mount.value, &key).expect("checked above");
        let mut conversations: Vec<ConversationId> =
            serde_json::from_value(current["conversations"].clone()).unwrap_or_default();
        conversations.extend(ids);
        conversations.sort();
        ops.push(Op::Set(
            NonEmptyPath::from_keys(&["tasks", &key, "conversations"]),
            serde_json::to_value(&conversations).unwrap_or(Value::Null),
        ));
    }
    if ops.is_empty() {
        return;
    }
    match apply_immutable(Some((*mount.value).clone()), &ops) {
        Ok(next) => mount.value = Arc::new(next),
        Err(error) => {
            drop(guard);
            inner.session.report(&Error::msg(format!(
                "Task graph failed to advance: {error}"
            )));
            return;
        }
    }
    let value = mount.value.clone();
    let observers: Vec<Arc<dyn ViewObserver>> = mount
        .observers
        .iter()
        .map(|(_, observer)| observer.clone())
        .collect();
    drop(guard);
    let frame_context = without_abort_signal(context);
    for observer in observers {
        let (value, ops, context) = (value.clone(), ops.clone(), frame_context.clone());
        let session = inner.session.clone();
        contained(
            move || observer.advance(&value, &ops, &context),
            move |error| session.report(&error),
        );
    }
}

fn node_of(record: &TaskRecord, conversations: &[ConversationId]) -> Value {
    let node = TaskGraphNode {
        id: record.id,
        kind: record.kind.clone(),
        conversation_id: record.conversation_id,
        owner: record.owner,
        background: record.background,
        abort_requested: record.abort_requested,
        state: state_of(record),
        conversations: conversations.to_vec(),
    };
    serde_json::to_value(node).unwrap_or(Value::Null)
}

fn state_of(record: &TaskRecord) -> TaskGraphState {
    let phase = |checkpoint: &Value| checkpoint["phase"].as_str().unwrap_or_default().to_owned();
    match &record.state {
        TaskState::Pending { checkpoint } => TaskGraphState::Pending {
            phase: phase(checkpoint),
        },
        TaskState::Running { checkpoint } => TaskGraphState::Running {
            phase: phase(checkpoint),
        },
        TaskState::Waiting {
            checkpoint,
            on,
            policy,
        } => TaskGraphState::Waiting {
            phase: phase(checkpoint),
            on: on.clone(),
            policy: *policy,
        },
        // Terminal records never reach here: they leave the graph.
        TaskState::Completing { outcome } | TaskState::Terminal { outcome } => {
            TaskGraphState::Completing {
                outcome: serde_json::to_value(outcome)
                    .ok()
                    .and_then(|value| value["status"].as_str().map(str::to_owned))
                    .unwrap_or_default(),
            }
        }
    }
}
