//! Session-to-observer bridges for one document incarnation. Port of `src/session/observation.ts`.
//!
//! * [`DocumentState`] is the Rust counterpart of Chord's `AttachedReplicatedState`: a hydrated,
//!   read-only value with synchronous, ordered, re-entrancy-safe deliveries.
//! * [`CommittedWatch`] is the serialized exact-frame watch with an asynchronous listener and bounded
//!   pending delivery (`MAX_PENDING_WATCH_FRAMES`).
//!
//! Values are `Option<Arc<Value>>`: `None` is the retired (`null`) value, and `Arc` identity is the
//! "exact committed value reference" the TypeScript tests compare with `toBe`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use pi_chord::context::{without_abort_signal, AbortSignal, Context};
use pi_chord::delta::Op;
use serde_json::Value;
use tokio::sync::{watch, Notify};

use crate::error::{Error, Result};
use crate::types::WatchEnd;

/// Observed value of one document incarnation; `None` once it is retired.
pub type ObservedValue = Option<Arc<Value>>;

/// Maximum exact committed frames retained behind one unavailable watch listener.
pub const MAX_PENDING_WATCH_FRAMES: usize = 100;

/// Canonical terminal update for a retired document incarnation: `[["r", null]]`.
pub fn retirement_operations() -> Vec<Op> {
    vec![Op::Replace(Value::Null)]
}

/// Kind of a state delivery.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeliveryKind {
    /// The value at subscription time.
    Hydrate,
    /// A committed change.
    Update,
}

/// Position of a delivery in the state's frame stream.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StateDelivery {
    /// Hydrate or update.
    pub kind: DeliveryKind,
    /// Frames published since attachment (0 at attachment).
    pub sequence: u64,
}

/// Listener of a [`DocumentState`].
pub type StateListener = Arc<dyn Fn(&ObservedValue, &Context, StateDelivery) + Send + Sync>;

/// Producer side of a [`DocumentState`], owned by the Session.
pub(crate) struct StateCore {
    value: Mutex<ObservedValue>,
    sequence: AtomicU64,
    /// Frames waiting for delivery, and whether a drain loop is running.
    pending: Mutex<(VecDeque<(ObservedValue, Context, u64)>, bool)>,
    subscribers: Mutex<Vec<(u64, StateListener)>>,
    next_subscriber: AtomicU64,
    disposed: AtomicBool,
    retired: AtomicBool,
    release: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl StateCore {
    pub(crate) fn new(value: Arc<Value>, release: Box<dyn FnOnce() + Send>) -> Arc<Self> {
        Arc::new(StateCore {
            value: Mutex::new(Some(value)),
            sequence: AtomicU64::new(0),
            pending: Mutex::new((VecDeque::new(), false)),
            subscribers: Mutex::new(Vec::new()),
            next_subscriber: AtomicU64::new(1),
            disposed: AtomicBool::new(false),
            retired: AtomicBool::new(false),
            release: Mutex::new(Some(release)),
        })
    }

    /// Publish one committed frame. A retirement (`None`) is the last.
    pub(crate) fn advance(&self, value: ObservedValue, context: &Context) {
        if self.disposed.load(Ordering::Acquire) || self.retired.load(Ordering::Acquire) {
            return;
        }
        if value.is_none() {
            self.retired.store(true, Ordering::Release);
        }
        let sequence = self.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        // A state's frames carry no caller cancellation.
        self.pending
            .lock()
            .0
            .push_back((value, without_abort_signal(context), sequence));
        self.drain();
    }

    fn drain(&self) {
        {
            let mut pending = self.pending.lock();
            if pending.1 {
                return;
            }
            pending.1 = true;
        }
        loop {
            let frame = {
                let mut pending = self.pending.lock();
                match pending.0.pop_front() {
                    Some(frame) => frame,
                    None => {
                        pending.1 = false;
                        return;
                    }
                }
            };
            let (value, context, sequence) = frame;
            if self.disposed.load(Ordering::Acquire) {
                continue;
            }
            *self.value.lock() = value.clone();
            let listeners: Vec<StateListener> = self
                .subscribers
                .lock()
                .iter()
                .map(|(_, l)| l.clone())
                .collect();
            let delivery = StateDelivery {
                kind: DeliveryKind::Update,
                sequence,
            };
            for listener in listeners {
                listener(&value, &context, delivery);
            }
        }
    }

    /// Stop publishing; attached states keep their last value. A Session failure ends them the same way.
    pub(crate) fn close_session(&self) {
        self.dispose();
    }

    fn dispose(&self) {
        if self.disposed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.pending.lock().0.clear();
        self.subscribers.lock().clear();
        if let Some(release) = self.release.lock().take() {
            release();
        }
    }
}

/// Disposable, read-only state bound to one committed document incarnation
/// (`AttachedReplicatedState`). Created by [`Session::document_state`](crate::session::Session::document_state).
#[derive(Clone)]
pub struct DocumentState {
    core: Arc<StateCore>,
}

impl DocumentState {
    pub(crate) fn new(core: Arc<StateCore>) -> Self {
        DocumentState { core }
    }

    /// The latest published immutable value; `None` once the incarnation was retired. The same `Arc`
    /// the commit published, shared with every other observer.
    pub fn value(&self) -> ObservedValue {
        self.core.value.lock().clone()
    }

    /// Frames published since this state attached.
    pub fn sequence(&self) -> u64 {
        self.core.sequence.load(Ordering::Acquire)
    }

    /// Subscribe: the current value is delivered at once as a hydrate (sequence 0 when nothing was
    /// published yet), then every later change in order. Returns a function that unsubscribes.
    pub fn subscribe(
        &self,
        listener: impl Fn(&ObservedValue, &Context, StateDelivery) + Send + Sync + 'static,
    ) -> Box<dyn FnOnce() + Send + Sync> {
        let listener: StateListener = Arc::new(listener);
        let id = self.core.next_subscriber.fetch_add(1, Ordering::AcqRel);
        if !self.core.disposed.load(Ordering::Acquire) {
            self.core.subscribers.lock().push((id, listener.clone()));
        }
        let value = self.value();
        listener(
            &value,
            pi_chord::context::background_context(),
            StateDelivery {
                kind: DeliveryKind::Hydrate,
                sequence: self.sequence(),
            },
        );
        let core = self.core.clone();
        Box::new(move || {
            core.subscribers
                .lock()
                .retain(|(candidate, _)| *candidate != id)
        })
    }

    /// Idempotently release the Session attachment. The last published value remains readable.
    pub fn dispose(&self) {
        self.core.dispose();
    }
}

struct WatchFrame {
    value: ObservedValue,
    ops: Vec<Op>,
    context: Context,
}

/// Asynchronous listener of a [`CommittedWatch`]: receives the exact immutable value and operations of one
/// committed frame; an error ends the watch with [`WatchEnd::ListenerError`].
pub type WatchListener =
    Arc<dyn Fn(ObservedValue, Vec<Op>, Context) -> BoxFuture<'static, Result<()>> + Send + Sync>;

struct WatchState {
    value: ObservedValue,
    listener: Option<WatchListener>,
    pending: VecDeque<WatchFrame>,
    started: bool,
    scheduled: bool,
    running: bool,
    retired: bool,
    end: Option<WatchEnd>,
}

pub(crate) struct WatchCore {
    state: Mutex<WatchState>,
    detach: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    report: Arc<dyn Fn(&Error) + Send + Sync>,
    replace: Option<Arc<dyn Fn() -> ObservedValue + Send + Sync>>,
    closed: watch::Sender<Option<WatchEnd>>,
    ended: Notify,
}

/// Serialized exact-frame watch bound to one document incarnation. A `None` value retires it.
/// Created by [`Session::watch_doc`](crate::session::Session::watch_doc).
#[derive(Clone)]
pub struct CommittedWatch {
    core: Arc<WatchCore>,
}

impl WatchCore {
    pub(crate) fn new(
        value: Arc<Value>,
        detach: Box<dyn FnOnce() + Send>,
        report: Arc<dyn Fn(&Error) + Send + Sync>,
        replace: Option<Arc<dyn Fn() -> ObservedValue + Send + Sync>>,
    ) -> Arc<Self> {
        let (closed, _) = watch::channel(None);
        Arc::new(WatchCore {
            state: Mutex::new(WatchState {
                value: Some(value),
                listener: None,
                pending: VecDeque::new(),
                started: false,
                scheduled: false,
                running: false,
                retired: false,
                end: None,
            }),
            detach: Mutex::new(Some(detach)),
            report,
            replace,
            closed,
            ended: Notify::new(),
        })
    }

    /// Publish one committed frame to the watch.
    pub(crate) fn advance(self: &Arc<Self>, value: ObservedValue, ops: Vec<Op>, context: &Context) {
        let schedule = {
            let mut state = self.state.lock();
            if state.end.is_some() || state.retired {
                return;
            }
            if value.is_none() {
                state.retired = true;
            }
            if state.pending.len() >= MAX_PENDING_WATCH_FRAMES {
                state.pending.clear();
                let replacement = self
                    .replace
                    .as_ref()
                    .map_or_else(|| value.clone(), |replace| replace());
                let root = replacement
                    .as_ref()
                    .map_or(Value::Null, |value| (**value).clone());
                state.pending.push_back(WatchFrame {
                    value: replacement,
                    ops: vec![Op::Replace(root)],
                    context: context.clone(),
                });
            } else {
                state.pending.push_back(WatchFrame {
                    value,
                    ops,
                    context: context.clone(),
                });
            }
            state.started
        };
        if schedule {
            self.schedule();
        }
    }

    fn schedule(self: &Arc<Self>) {
        {
            let mut state = self.state.lock();
            if state.scheduled || state.running || state.end.is_some() {
                return;
            }
            state.scheduled = true;
        }
        let core = self.clone();
        tokio::spawn(async move {
            core.state.lock().scheduled = false;
            core.drain().await;
        });
    }

    async fn drain(self: &Arc<Self>) {
        {
            let mut state = self.state.lock();
            if state.running || state.end.is_some() || !state.started {
                return;
            }
            state.running = true;
        }
        loop {
            let (frame, listener) = {
                let mut state = self.state.lock();
                if state.end.is_some() {
                    break;
                }
                let Some(frame) = state.pending.pop_front() else {
                    break;
                };
                state.value = frame.value.clone();
                (
                    frame,
                    state
                        .listener
                        .clone()
                        .expect("started watch has a listener"),
                )
            };
            let delivery_context = without_abort_signal(&frame.context);
            let retired = frame.value.is_none();
            let result = listener(frame.value, frame.ops, delivery_context).await;
            if let Err(error) = result {
                if self.state.lock().end.is_none() {
                    (self.report)(&error);
                    self.terminate(WatchEnd::ListenerError(error));
                }
                break;
            }
            if retired {
                self.terminate(WatchEnd::Retired);
                break;
            }
        }
        let reschedule = {
            let mut state = self.state.lock();
            state.running = false;
            state.end.is_none() && !state.pending.is_empty()
        };
        if reschedule {
            self.schedule();
        }
    }

    /// End the watch, once: detach, drop pending frames and settle `closed`. A callback already running keeps running.
    pub(crate) fn terminate(&self, end: WatchEnd) {
        {
            let mut state = self.state.lock();
            if state.end.is_some() {
                return;
            }
            state.end = Some(end.clone());
            state.pending.clear();
        }
        if let Some(detach) = self.detach.lock().take() {
            detach();
        }
        self.ended.notify_waiters();
        self.closed.send_replace(Some(end));
    }

    pub(crate) fn close_session(&self, failure: Option<Error>) {
        self.terminate(match failure {
            None => WatchEnd::SessionClosed,
            Some(error) => WatchEnd::SessionFailed(error),
        });
    }
}

impl CommittedWatch {
    pub(crate) fn new(core: Arc<WatchCore>) -> Self {
        CommittedWatch { core }
    }

    /// Acquisition value before `start`; the latest delivered immutable value afterward.
    pub fn value(&self) -> ObservedValue {
        self.core.state.lock().value.clone()
    }

    /// Install the sole asynchronous listener. Never invokes it inline.
    pub fn start(
        &self,
        listener: impl Fn(ObservedValue, Vec<Op>, Context) -> BoxFuture<'static, Result<()>>
            + Send
            + Sync
            + 'static,
    ) -> Result<()> {
        let schedule = {
            let mut state = self.core.state.lock();
            if state.started {
                return Err(Error::msg("Watch is already started"));
            }
            if state.end.is_some() {
                return Err(Error::msg("Watch is stopped"));
            }
            state.started = true;
            state.listener = Some(Arc::new(listener));
            !state.pending.is_empty()
        };
        if schedule {
            self.core.schedule();
        }
        Ok(())
    }

    /// Idempotently stop future callbacks and return this watch's terminal result.
    pub async fn stop(&self) -> WatchEnd {
        self.core.terminate(WatchEnd::Stopped);
        self.closed().await
    }

    /// Settle when the watch terminates; an already-running callback remains caller-owned.
    pub async fn closed(&self) -> WatchEnd {
        let mut receiver = self.core.closed.subscribe();
        loop {
            if let Some(end) = receiver.borrow_and_update().clone() {
                return end;
            }
            if receiver.changed().await.is_err() {
                return WatchEnd::Stopped;
            }
        }
    }

    /// End the watch as cancelled when `signal` aborts.
    pub fn observe_cancellation(&self, signal: AbortSignal) -> Result<()> {
        if self.core.state.lock().end.is_some() {
            return Ok(());
        }
        let core = self.core.clone();
        tokio::spawn(async move {
            let ended = core.ended.notified();
            tokio::pin!(ended);
            // Register interest before the abort check so an end between the two is not missed.
            ended.as_mut().enable();
            if core.state.lock().end.is_some() {
                return;
            }
            tokio::select! {
                _ = signal.wait() => core.terminate(WatchEnd::Cancelled),
                _ = &mut ended => {}
            }
        });
        Ok(())
    }

    /// End the watch as cancelled.
    pub fn cancel(&self) {
        self.core.terminate(WatchEnd::Cancelled);
    }
}
