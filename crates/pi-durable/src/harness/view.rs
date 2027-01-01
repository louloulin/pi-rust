//! Conversation view mounts: the active transcript and built-in documents of one conversation as one JSON value that
//! advances from the Session's commit publications. Port of `harness/view.ts`.
//!
//! The view value is `{ "conversation": ConversationRecord, "entries": [EntryRecord], "docs": { kind: object } }`
//! (see [`ConversationView`] for the typed form). Observers receive the immutable `Arc<Value>` of each revision and the
//! operations that produced it, as the TypeScript observers do.
//!
//! Deviation: revisions are `serde_json::Value`s rebuilt along the changed path by `apply_immutable`, so a commit costs
//! a copy of the unchanged parts (the transcript included) where Chord shares them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::FutureExt;
use parking_lot::Mutex;
use pi_chord::context::{without_abort_signal, Context};
use pi_chord::delta::{apply_immutable, NonEmptyPath, Op, Seg};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::agent::agent_doc;
use super::context::{active_entries, capture_context_bounds};
use super::inbox::inbox_doc;
use super::live::live_doc;
use super::provider::provider_doc;
use super::usage::usage_doc;
use super::util::closed_error;
use crate::documents::DocToken;
use crate::error::{Error, Result};
use crate::ids::{ConversationId, DocumentId};
use crate::session::observation::{StateCore, WatchCore};
use crate::session::{contained, CommittedWatch, DocumentState, LineAccess, Session};
use crate::types::{
    CommitChange, CommitPublication, ConversationRecord, DocumentCommitChange, EntryRecord,
    JsonObject,
};

/// Structural mount of one conversation's active transcript and built-in documents.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConversationView {
    /// The conversation.
    pub conversation: ConversationRecord,
    /// Raw active entries: the head marker, then the non-head entries from its head.
    pub entries: Vec<EntryRecord>,
    /// Built-in conversation documents keyed by kind; absent documents are absent.
    pub docs: std::collections::BTreeMap<String, JsonObject>,
}

impl ConversationView {
    /// Read the typed view from a mount revision.
    pub fn from_value(value: &Value) -> Result<ConversationView> {
        Ok(serde_json::from_value(value.clone())?)
    }
}

/// Receives each next revision of a mount, and the Session's close. Callbacks run synchronously on the commit.
pub trait ViewObserver: Send + Sync {
    /// The mount advanced; `ops` are its operations.
    fn advance(&self, _value: &Arc<Value>, _ops: &[Op], _context: &Context) {}

    /// Every publication, after the mount took it; `ops` are the mount's, possibly none.
    fn publication(
        &self,
        _before: &Arc<Value>,
        _after: &Arc<Value>,
        _ops: &[Op],
        _publication: &CommitPublication,
        _context: &Context,
    ) {
    }

    /// The Session closed or failed.
    fn close_session(&self, failure: Option<Error>);
}

/// [`ViewObserver`] feeding a [`DocumentState`].
#[derive(Clone)]
pub(crate) struct StateObserver(pub(crate) Arc<StateCore>);

impl ViewObserver for StateObserver {
    fn advance(&self, value: &Arc<Value>, _ops: &[Op], context: &Context) {
        self.0.advance(Some(value.clone()), context);
    }

    fn close_session(&self, _failure: Option<Error>) {
        self.0.close_session();
    }
}

/// [`ViewObserver`] feeding a [`CommittedWatch`].
#[derive(Clone)]
pub(crate) struct WatchObserver(pub(crate) Arc<WatchCore>);

impl ViewObserver for WatchObserver {
    fn advance(&self, value: &Arc<Value>, ops: &[Op], context: &Context) {
        self.0.advance(Some(value.clone()), ops.to_vec(), context);
    }

    fn close_session(&self, failure: Option<Error>) {
        self.0.close_session(failure);
    }
}

/// A started-by-the-caller watch whose lifetime `context` governs: an already cancelled context stops it at once.
pub(crate) fn govern_watch(watch: &CommittedWatch, context: &Context) -> Result<()> {
    if let Some(signal) = context.abort_signal() {
        if let Some(reason) = signal.reason() {
            watch.cancel();
            return Err(Error::Aborted(pi_chord::context::AbortError::new(reason)));
        }
        watch.observe_cancellation(signal.clone())?;
    }
    Ok(())
}

/// Detaches an observer; the mount goes with its last observer.
pub type Detach = Arc<dyn Fn() + Send + Sync>;

fn mounted_tokens() -> [&'static DocToken; 5] {
    [
        agent_doc(),
        live_doc(),
        inbox_doc(),
        provider_doc(),
        usage_doc(),
    ]
}

struct Mount {
    value: Arc<Value>,
    /// Mounted incarnation and definition version per kind; another incarnation or version is set whole.
    docs: HashMap<String, (DocumentId, u32)>,
    observers: Vec<(u64, Arc<dyn ViewObserver>)>,
}

struct ViewsInner {
    session: Session,
    mounts: Mutex<HashMap<ConversationId, Mount>>,
    closed: AtomicBool,
    next_observer: AtomicU64,
}

/// The Harness's conversation view mounts: at most one per conversation, built on the Session line by its first
/// observer and dropped with its last. Each mount advances from the Session's commit publications, which are durable.
#[derive(Clone)]
pub struct ConversationViews {
    inner: Arc<ViewsInner>,
}

impl ConversationViews {
    /// Register on `session`'s commit and close notifications.
    pub fn new(session: &Session) -> Result<ConversationViews> {
        let inner = Arc::new(ViewsInner {
            session: session.clone(),
            mounts: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
            next_observer: AtomicU64::new(1),
        });
        let on_commit = inner.clone();
        // Held for the Session's lifetime.
        let _ = session.observe_commits(move |publication, context| {
            let ids: Vec<ConversationId> = on_commit.mounts.lock().keys().copied().collect();
            for id in ids {
                advance(&on_commit, id, publication, context);
            }
        })?;
        let on_close = inner.clone();
        let _ = session.subscribe_close(move || {
            on_close.closed.store(true, Ordering::Release);
            let mounts: Vec<Mount> = on_close
                .mounts
                .lock()
                .drain()
                .map(|(_, mount)| mount)
                .collect();
            let failure = on_close.session.failure();
            for mount in mounts {
                for (_, observer) in mount.observers {
                    let failure = failure.clone();
                    let session = on_close.session.clone();
                    contained(
                        move || observer.close_session(failure),
                        move |error| session.report(&error),
                    );
                }
            }
        })?;
        Ok(ConversationViews { inner })
    }

    /// Report an observer's listener error through the Harness.
    pub fn report(&self, error: &Error) {
        self.inner.session.report(error);
    }

    /// A disposable read-only state of the view; its value is the view JSON (see [`ConversationView`]).
    pub async fn state(&self, id: ConversationId, context: &Context) -> Result<DocumentState> {
        let (observer, _) = self
            .attach(
                id,
                context,
                |_, _| async { Ok(()) }.boxed(),
                |value, detach, ()| {
                    StateObserver(StateCore::new(value, Box::new(move || detach())))
                },
            )
            .await?;
        Ok(DocumentState::new(observer.0))
    }

    /// A serialized exact-frame watch of the view; cancelling `context` stops it.
    pub async fn watch(&self, id: ConversationId, context: &Context) -> Result<CommittedWatch> {
        let session = self.inner.session.clone();
        let (observer, _) = self
            .attach(
                id,
                context,
                |_, _| async { Ok(()) }.boxed(),
                move |value, detach, ()| {
                    WatchObserver(WatchCore::new(
                        value,
                        Box::new(move || detach()),
                        Arc::new(move |error| session.report(error)),
                        None,
                    ))
                },
            )
            .await?;
        let watch = CommittedWatch::new(observer.0);
        govern_watch(&watch, context)?;
        Ok(watch)
    }

    /// Register an observer created from the current revision, atomically on the Session line: it sees every later
    /// publication and nothing earlier. `prepare` may read committed Storage, still on the line, before `create`.
    /// `create` gets the revision, `prepare`'s result and a detach function, and returns the observer.
    pub async fn attach<O, P>(
        &self,
        id: ConversationId,
        context: &Context,
        prepare: impl FnOnce(Arc<LineAccess>, Context) -> BoxFuture<'static, Result<P>> + Send + 'static,
        create: impl FnOnce(Arc<Value>, Detach, P) -> O + Send + 'static,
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
                    let line = Arc::new(line);
                    let existing = inner
                        .mounts
                        .lock()
                        .get(&id)
                        .map(|mount| mount.value.clone());
                    let (value, built) = match existing {
                        Some(value) => (value, None),
                        None => {
                            let (value, docs) =
                                build(&inner.session, &line, id, &job_context).await?;
                            (value, Some(docs))
                        }
                    };
                    let prepared = prepare(line.clone(), job_context.clone()).await?;
                    let observer_id = inner.next_observer.fetch_add(1, Ordering::AcqRel);
                    let detach: Detach = {
                        let inner = inner.clone();
                        Arc::new(move || {
                            let mut mounts = inner.mounts.lock();
                            if let Some(mount) = mounts.get_mut(&id) {
                                mount
                                    .observers
                                    .retain(|(candidate, _)| *candidate != observer_id);
                                if mount.observers.is_empty() {
                                    mounts.remove(&id);
                                }
                            }
                        })
                    };
                    let observer = create(value.clone(), detach.clone(), prepared);
                    // Close or cancellation may begin while the mount hydrates; register nothing then.
                    if inner.closed.load(Ordering::Acquire) {
                        return Err(closed_error(&inner.session));
                    }
                    if let Some(signal) = job_context.abort_signal() {
                        if let Some(reason) = signal.reason() {
                            return Err(Error::Aborted(pi_chord::context::AbortError::new(reason)));
                        }
                    }
                    let mut mounts = inner.mounts.lock();
                    let mount = mounts.entry(id).or_insert_with(|| {
                        let docs = built.unwrap_or_default();
                        Mount {
                            value,
                            docs,
                            observers: Vec::new(),
                        }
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

async fn build(
    session: &Session,
    line: &LineAccess,
    id: ConversationId,
    context: &Context,
) -> Result<(Arc<Value>, HashMap<String, (DocumentId, u32)>)> {
    let storage = line.storage();
    let Some(conversation) = storage.conversation(id, context).await? else {
        return Err(Error::msg(format!("Conversation {id} does not exist")));
    };
    let bounds = capture_context_bounds(storage, id, context, None).await?;
    let entries = active_entries(storage, id, bounds.as_ref(), context).await?;
    let mut docs = serde_json::Map::new();
    let mut incarnations = HashMap::new();
    for token in mounted_tokens() {
        let Some(loaded) = session
            .conversation_document_on_line(token, id, context)
            .await?
        else {
            continue;
        };
        docs.insert(token.definition.kind.clone(), (*loaded.value).clone());
        incarnations.insert(
            token.definition.kind.clone(),
            (loaded.record.id, loaded.version),
        );
    }
    let value = serde_json::json!({
        "conversation": serde_json::to_value(&conversation)?,
        "entries": serde_json::to_value(&entries)?,
        "docs": Value::Object(docs),
    });
    Ok((Arc::new(value), incarnations))
}

/// Derive the mount's operations from one publication, apply them, and hand the revision to every observer; one that
/// panics is reported, and the others still get it.
fn advance(
    inner: &Arc<ViewsInner>,
    id: ConversationId,
    publication: &CommitPublication,
    context: &Context,
) {
    let mut mounts = inner.mounts.lock();
    let Some(mount) = mounts.get_mut(&id) else {
        return;
    };
    let mounted_kinds: Vec<String> = mounted_tokens()
        .iter()
        .map(|token| token.definition.kind.clone())
        .collect();
    let mut doc_ops: Vec<Op> = Vec::new();
    let mut entry_ops: Vec<Op> = Vec::new();
    // Shadow of the entries' (id, head), to place head markers; entry writes are published in ID order.
    let mut shadow: Vec<(u64, Option<u64>)> = mount.value["entries"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .map(|entry| (entry["id"].as_u64().unwrap_or(0), entry["head"].as_u64()))
                .collect()
        })
        .unwrap_or_default();
    for change in &publication.changes {
        match change {
            CommitChange::Entry(entry) if entry.conversation_id == id => {
                let value = serde_json::to_value(entry).unwrap_or(Value::Null);
                match entry.head {
                    None => {
                        entry_ops.push(Op::Patch {
                            path: vec![Seg::key("entries")],
                            index: shadow.len() as u64,
                            remove: 0,
                            items: vec![value],
                        });
                        shadow.push((entry.id.0 as u64, None));
                    }
                    Some(target) => {
                        // A head marker keeps the non-head entries from its head, which are always a suffix, and goes
                        // in front.
                        let kept = shadow
                            .iter()
                            .position(|(entry_id, head)| {
                                head.is_none() && *entry_id >= target.0 as u64
                            })
                            .unwrap_or(shadow.len());
                        entry_ops.push(Op::Patch {
                            path: vec![Seg::key("entries")],
                            index: 0,
                            remove: kept as u64,
                            items: vec![value],
                        });
                        shadow.splice(0..kept, [(entry.id.0 as u64, Some(target.0 as u64))]);
                    }
                }
            }
            CommitChange::Document(DocumentCommitChange::Document {
                record,
                conversation_id,
                version,
                value,
                ops,
            }) if *conversation_id == Some(id) => {
                if !mounted_kinds.contains(&record.kind) || record.key.is_some() {
                    continue;
                }
                let path = NonEmptyPath::from_keys(&["docs", &record.kind]);
                let mounted = mount.docs.get(&record.kind).copied();
                match value {
                    None => {
                        if mounted.map(|(doc, _)| doc) != Some(record.id) {
                            continue;
                        }
                        mount.docs.remove(&record.kind);
                        doc_ops.push(Op::Delete(path));
                    }
                    Some(value) => {
                        let version = version.unwrap_or(0);
                        if mounted == Some((record.id, version)) {
                            doc_ops.extend(ops.iter().map(|op| prefixed(op, &path)));
                        } else {
                            mount.docs.insert(record.kind.clone(), (record.id, version));
                            doc_ops.push(Op::Set(path, (**value).clone()));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let before = mount.value.clone();
    let mut ops = doc_ops;
    ops.extend(entry_ops);
    let frame_context = without_abort_signal(context);
    if !ops.is_empty() {
        match apply_immutable(Some((*mount.value).clone()), &ops) {
            Ok(next) => mount.value = Arc::new(next),
            Err(error) => {
                drop(mounts);
                inner.session.report(&Error::msg(format!(
                    "View mount of conversation {id} failed to advance: {error}"
                )));
                return;
            }
        }
    }
    let after = mount.value.clone();
    let observers: Vec<Arc<dyn ViewObserver>> = mount
        .observers
        .iter()
        .map(|(_, observer)| observer.clone())
        .collect();
    drop(mounts);
    if !ops.is_empty() {
        for observer in &observers {
            let (observer, after, ops, context) = (
                observer.clone(),
                after.clone(),
                ops.clone(),
                frame_context.clone(),
            );
            let session = inner.session.clone();
            contained(
                move || observer.advance(&after, &ops, &context),
                move |error| session.report(&error),
            );
        }
    }
    for observer in &observers {
        let (observer, before, after, ops, publication, context) = (
            observer.clone(),
            before.clone(),
            after.clone(),
            ops.clone(),
            publication.clone(),
            frame_context.clone(),
        );
        let session = inner.session.clone();
        contained(
            move || observer.publication(&before, &after, &ops, &publication, &context),
            move |error| session.report(&error),
        );
    }
}

/// `op` moved under `prefix`; a root replacement becomes a set of the prefix.
fn prefixed(op: &Op, prefix: &NonEmptyPath) -> Op {
    let at = |path: &[Seg]| -> Vec<Seg> {
        let mut full = prefix.to_path();
        full.extend(path.iter().cloned());
        full
    };
    let non_empty = |path: &NonEmptyPath| -> NonEmptyPath {
        NonEmptyPath::try_new(at(path.as_slice())).expect("a prefixed path is not empty")
    };
    match op {
        Op::Replace(value) => Op::Set(prefix.clone(), value.clone()),
        Op::Set(path, value) => Op::Set(non_empty(path), value.clone()),
        Op::Delete(path) => Op::Delete(non_empty(path)),
        Op::Append(path, text) => Op::Append(non_empty(path), text.clone()),
        Op::Truncate(path, count) => Op::Truncate(non_empty(path), *count),
        Op::Patch {
            path,
            index,
            remove,
            items,
        } => Op::Patch {
            path: at(path),
            index: *index,
            remove: *remove,
            items: items.clone(),
        },
        Op::Reorder { path, permutation } => Op::Reorder {
            path: at(path),
            permutation: permutation.clone(),
        },
    }
}
