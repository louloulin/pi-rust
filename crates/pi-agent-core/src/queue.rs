//! Queue draining — `all` vs `one-at-a-time`. Mirrors `QueueMode` in
//! `packages/agent/src/types.ts`.

use std::sync::Arc;

use parking_lot::Mutex;
use pi_protocol::Message;

/// Policy used when the agent loop reaches a queue drain point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QueueMode {
    /// Drain every queued message at the drain point.
    ///
    /// The default for [`MessageQueue`] specifically: `Agent::prompt`
    /// enqueues and drains in one step, so a message an extension steered
    /// in mid-turn has to survive that drain to be delivered at all. It is
    /// *not* upstream's default for the `steeringMode` / `followUpMode`
    /// settings, which is `one-at-a-time` (`agent.ts:231-232`).
    #[default]
    All,
    /// Drain only the oldest queued message; leave the rest for the next drain point.
    OneAtATime,
}

impl QueueMode {
    /// The wire / settings spelling (`"all"`, `"one-at-a-time"`).
    pub fn as_str(self) -> &'static str {
        match self {
            QueueMode::All => "all",
            QueueMode::OneAtATime => "one-at-a-time",
        }
    }

    /// Parse the wire / settings spelling.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "all" => Some(QueueMode::All),
            "one-at-a-time" => Some(QueueMode::OneAtATime),
            _ => None,
        }
    }
}

/// Per-session message queue.
#[derive(Debug, Default)]
pub struct MessageQueue {
    mode: QueueMode,
    pending: Vec<Message>,
}

impl MessageQueue {
    /// Construct a queue with the given mode.
    pub fn new(mode: QueueMode) -> Self {
        Self {
            mode,
            pending: Vec::new(),
        }
    }

    /// Enqueue a message at the tail.
    pub fn push(&mut self, message: Message) {
        self.pending.push(message);
    }

    /// True when there is at least one queued message.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Drop every queued message.
    pub fn clear(&mut self) {
        self.pending.clear();
    }

    /// Drain according to the configured [`QueueMode`].
    pub fn drain(&mut self) -> Vec<Message> {
        match self.mode {
            QueueMode::All => std::mem::take(&mut self.pending),
            QueueMode::OneAtATime => {
                if self.pending.is_empty() {
                    Vec::new()
                } else {
                    vec![self.pending.remove(0)]
                }
            }
        }
    }
}

/// One of the two run-time message queues — upstream's
/// `PendingMessageQueue` (`packages/agent/src/agent.ts`).
///
/// Unlike [`MessageQueue`] (the pre-run prompt queue [`Agent::prompt`]
/// drains), these queues are polled *by the loop* while a run is live:
/// steering at every turn boundary, follow-up only when the agent would
/// otherwise stop.
///
/// [`Agent::prompt`]: crate::Agent::prompt
#[derive(Debug, Clone)]
pub struct PendingMessageQueue {
    mode: QueueMode,
    messages: Vec<Message>,
}

impl PendingMessageQueue {
    /// An empty queue drained according to `mode`.
    pub fn new(mode: QueueMode) -> Self {
        Self {
            mode,
            messages: Vec::new(),
        }
    }

    /// The drain policy.
    pub fn mode(&self) -> QueueMode {
        self.mode
    }

    /// Replace the drain policy. Applies from the next drain.
    pub fn set_mode(&mut self, mode: QueueMode) {
        self.mode = mode;
    }

    /// Append a message.
    pub fn enqueue(&mut self, message: Message) {
        self.messages.push(message);
    }

    /// True when at least one message is waiting.
    pub fn has_items(&self) -> bool {
        !self.messages.is_empty()
    }

    /// Number of waiting messages.
    pub fn len(&self) -> usize {
        self.messages.len()
    }

    /// True when nothing is waiting.
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    /// Every waiting message, in arrival order, without consuming any.
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// The messages the next drain would return, without consuming them.
    pub fn peek(&self) -> Vec<Message> {
        match self.mode {
            QueueMode::All => self.messages.clone(),
            QueueMode::OneAtATime => self.messages.first().cloned().into_iter().collect(),
        }
    }

    /// Remove and return the messages selected by the mode: every message
    /// for `all`, the oldest one for `one-at-a-time`.
    pub fn drain(&mut self) -> Vec<Message> {
        match self.mode {
            QueueMode::All => std::mem::take(&mut self.messages),
            QueueMode::OneAtATime => {
                if self.messages.is_empty() {
                    Vec::new()
                } else {
                    vec![self.messages.remove(0)]
                }
            }
        }
    }

    /// Drop every waiting message.
    pub fn clear(&mut self) {
        self.messages.clear();
    }
}

/// Callback told about every queue mutation made through an
/// [`AgentQueues`] handle (the `queue_update` event source).
pub type QueueNotifier = Arc<dyn Fn(&[Message], &[Message]) + Send + Sync>;

struct AgentQueuesInner {
    steering: PendingMessageQueue,
    follow_up: PendingMessageQueue,
    notifier: Option<QueueNotifier>,
}

impl Default for AgentQueuesInner {
    fn default() -> Self {
        Self {
            steering: PendingMessageQueue::new(QueueMode::OneAtATime),
            follow_up: PendingMessageQueue::new(QueueMode::OneAtATime),
            notifier: None,
        }
    }
}

/// Shared handle to an agent's steering and follow-up queues.
///
/// Upstream keeps two independent queues (`agent.ts` `steeringQueue` /
/// `followUpQueue`) that the loop polls through `getSteeringMessages` /
/// `getFollowUpMessages`:
///
/// * **steering** is polled before the first turn and after every
///   `turn_end`, so a steered message is injected at the next turn boundary
///   even while tool calls keep the run going;
/// * **follow-up** is polled only when the agent would otherwise stop.
///
/// A run holds `&mut Agent` for its whole lifetime, so the queues live
/// behind an `Arc`: a host clones the handle ([`Agent::queues`]) before
/// starting a run and steers into it from another task while the run is
/// live. Cloning shares the queues. Both default to `one-at-a-time`, the
/// upstream default.
///
/// [`Agent::queues`]: crate::Agent::queues
#[derive(Clone, Default)]
pub struct AgentQueues {
    inner: Arc<Mutex<AgentQueuesInner>>,
}

impl std::fmt::Debug for AgentQueues {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = self.inner.lock();
        f.debug_struct("AgentQueues")
            .field("steering", &inner.steering)
            .field("follow_up", &inner.follow_up)
            .finish()
    }
}

impl AgentQueues {
    /// Empty queues with the given drain modes.
    pub fn new(steering_mode: QueueMode, follow_up_mode: QueueMode) -> Self {
        let queues = Self::default();
        {
            let mut inner = queues.inner.lock();
            inner.steering.set_mode(steering_mode);
            inner.follow_up.set_mode(follow_up_mode);
        }
        queues
    }

    /// Install (or clear) the callback told about every mutation made
    /// through [`steer`](Self::steer), [`follow_up`](Self::follow_up) and the
    /// `clear_*` methods. Loop-side drains do not notify: the loop reports
    /// them on its own event feed.
    pub fn set_notifier(&self, notifier: Option<QueueNotifier>) {
        self.inner.lock().notifier = notifier;
    }

    fn mutate<R>(&self, notify: bool, f: impl FnOnce(&mut AgentQueuesInner) -> R) -> R {
        let (result, notification) = {
            let mut inner = self.inner.lock();
            let result = f(&mut inner);
            let notification = if notify {
                inner.notifier.clone().map(|notifier| {
                    let steering = inner.steering.messages().to_vec();
                    let follow_up = inner.follow_up.messages().to_vec();
                    (notifier, steering, follow_up)
                })
            } else {
                None
            };
            (result, notification)
        };
        // Called outside the lock so a notifier that reads the queues back
        // cannot deadlock.
        if let Some((notifier, steering, follow_up)) = notification {
            notifier(&steering, &follow_up);
        }
        result
    }

    /// Queue a message to be injected at the next turn boundary (upstream
    /// `Agent.steer`).
    pub fn steer(&self, message: Message) {
        self.mutate(true, |inner| inner.steering.enqueue(message));
    }

    /// Queue a message to run only once the agent would otherwise stop
    /// (upstream `Agent.followUp`).
    pub fn follow_up(&self, message: Message) {
        self.mutate(true, |inner| inner.follow_up.enqueue(message));
    }

    /// [`follow_up`](Self::follow_up) without notifying the installed
    /// notifier — for callers that report the change on their own feed.
    pub(crate) fn follow_up_silent(&self, message: Message) {
        self.mutate(false, |inner| inner.follow_up.enqueue(message));
    }

    /// [`steer`](Self::steer) without notifying the installed notifier.
    pub(crate) fn steer_silent(&self, message: Message) {
        self.mutate(false, |inner| inner.steering.enqueue(message));
    }

    /// Drain the steering queue per its mode. Does not notify.
    pub fn drain_steering(&self) -> Vec<Message> {
        self.mutate(false, |inner| inner.steering.drain())
    }

    /// Drain the follow-up queue per its mode. Does not notify.
    pub fn drain_follow_up(&self) -> Vec<Message> {
        self.mutate(false, |inner| inner.follow_up.drain())
    }

    /// Remove every queued steering message.
    pub fn clear_steering(&self) {
        self.mutate(true, |inner| inner.steering.clear());
    }

    /// Remove every queued follow-up message.
    pub fn clear_follow_up(&self) {
        self.mutate(true, |inner| inner.follow_up.clear());
    }

    /// Remove every queued message from both queues.
    pub fn clear_all(&self) {
        self.mutate(true, |inner| {
            inner.steering.clear();
            inner.follow_up.clear();
        });
    }

    /// True when either queue holds a message.
    pub fn has_queued(&self) -> bool {
        let inner = self.inner.lock();
        inner.steering.has_items() || inner.follow_up.has_items()
    }

    /// The messages the next turn would receive, without consuming them:
    /// steering first, follow-up only when no steering is waiting (upstream
    /// `peekQueuedMessages`).
    pub fn peek(&self) -> Vec<Message> {
        let inner = self.inner.lock();
        let steering = inner.steering.peek();
        if steering.is_empty() {
            inner.follow_up.peek()
        } else {
            steering
        }
    }

    /// Snapshot of both queues: `(steering, follow_up)`.
    pub fn snapshot(&self) -> (Vec<Message>, Vec<Message>) {
        let inner = self.inner.lock();
        (
            inner.steering.messages().to_vec(),
            inner.follow_up.messages().to_vec(),
        )
    }

    /// Number of queued steering messages.
    pub fn steering_len(&self) -> usize {
        self.inner.lock().steering.len()
    }

    /// Number of queued follow-up messages.
    pub fn follow_up_len(&self) -> usize {
        self.inner.lock().follow_up.len()
    }

    /// Drain mode of the steering queue.
    pub fn steering_mode(&self) -> QueueMode {
        self.inner.lock().steering.mode()
    }

    /// Replace the drain mode of the steering queue.
    pub fn set_steering_mode(&self, mode: QueueMode) {
        self.inner.lock().steering.set_mode(mode);
    }

    /// Drain mode of the follow-up queue.
    pub fn follow_up_mode(&self) -> QueueMode {
        self.inner.lock().follow_up.mode()
    }

    /// Replace the drain mode of the follow-up queue.
    pub fn set_follow_up_mode(&self, mode: QueueMode) {
        self.inner.lock().follow_up.set_mode(mode);
    }
}
