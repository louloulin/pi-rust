//! Single-threaded scheduling primitives the runtime is built on.
//!
//! Upstream leans on promises, `AbortSignal` and `setTimeout`. The Rust port
//! keeps `pi-chord` runtime-agnostic: futures are `LocalBoxFuture`s run by
//! whatever local executor the host gives it (a [`Runtime`] carries its
//! spawner), and time comes from an injected [`Clock`], so tests advance a
//! [`TestClock`] by hand instead of sleeping.
//!
//! | Primitive | Replaces |
//! | --- | --- |
//! | [`CancelToken`] | `AbortController` / `AbortSignal`, with a [`ChordError`] reason |
//! | [`Settle`] | a promise that settles once and is awaited by many |
//! | [`Inflight`] | a `Set<Promise>` of running work with "wait until empty" |
//! | [`Clock`] | `Date.now` / `setTimeout` |
//! | [`Runtime`] | the event loop: clock plus spawner |

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use futures::future::LocalBoxFuture;
use futures::task::{LocalSpawn, LocalSpawnExt};

use super::errors::{ChordError, ChordErrorCode, ChordResult};

type Callback<T> = Box<dyn FnOnce(&T)>;

/// Removes a listener or subscription when called.
pub type Remove = Box<dyn FnOnce()>;

// ─── CancelToken ─────────────────────────────────────────────────────────────

struct CancelInner {
    reason: RefCell<Option<ChordError>>,
    listeners: RefCell<Vec<(u64, Callback<ChordError>)>>,
    wakers: RefCell<Vec<Waker>>,
    next: Cell<u64>,
}

/// A cancellation flag with a [`ChordError`] reason. Cloning shares it; the
/// first `abort` wins and notifies listeners and waiters once.
#[derive(Clone)]
pub struct CancelToken(Rc<CancelInner>);

impl std::fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancelToken")
            .field("aborted", &self.aborted())
            .finish()
    }
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    /// A token that is not aborted.
    pub fn new() -> Self {
        Self(Rc::new(CancelInner {
            reason: RefCell::new(None),
            listeners: RefCell::new(Vec::new()),
            wakers: RefCell::new(Vec::new()),
            next: Cell::new(0),
        }))
    }

    /// Whether two handles are the same token.
    pub fn same(&self, other: &CancelToken) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// Whether `abort` was called.
    pub fn aborted(&self) -> bool {
        self.0.reason.borrow().is_some()
    }

    /// Why it was aborted.
    pub fn reason(&self) -> Option<ChordError> {
        self.0.reason.borrow().clone()
    }

    /// Aborts with `reason`. Later calls change nothing.
    pub fn abort(&self, reason: ChordError) {
        if self.0.reason.borrow().is_some() {
            return;
        }
        *self.0.reason.borrow_mut() = Some(reason.clone());
        let listeners: Vec<_> = self.0.listeners.borrow_mut().drain(..).collect();
        for (_, listener) in listeners {
            listener(&reason);
        }
        for waker in self.0.wakers.borrow_mut().drain(..) {
            waker.wake();
        }
    }

    /// Calls `listener` when aborted (at once if it already is). The returned
    /// function removes the listener.
    pub fn on_abort(&self, listener: impl FnOnce(&ChordError) + 'static) -> Box<dyn FnOnce()> {
        if let Some(reason) = self.reason() {
            listener(&reason);
            return Box::new(|| {});
        }
        let id = self.0.next.get() + 1;
        self.0.next.set(id);
        self.0.listeners.borrow_mut().push((id, Box::new(listener)));
        let inner = Rc::clone(&self.0);
        Box::new(move || inner.listeners.borrow_mut().retain(|(i, _)| *i != id))
    }

    /// Resolves with the reason once aborted.
    pub fn wait(&self) -> impl Future<Output = ChordError> + 'static {
        let token = self.clone();
        std::future::poll_fn(move |cx| match token.reason() {
            Some(reason) => Poll::Ready(reason),
            None => {
                token.0.wakers.borrow_mut().push(cx.waker().clone());
                Poll::Pending
            }
        })
    }

    /// A token aborted with the first of `sources` to abort, and a function
    /// that stops following them. Sources hold no reference back to a token
    /// that was released, so a short-lived call context never pins a
    /// long-lived source.
    pub fn linked(sources: &[CancelToken]) -> (CancelToken, Box<dyn FnOnce()>) {
        let linked = CancelToken::new();
        let detach: Rc<RefCell<Vec<Remove>>> = Rc::new(RefCell::new(Vec::new()));
        let release = {
            let detach = Rc::clone(&detach);
            move || {
                let removers: Vec<_> = detach.borrow_mut().drain(..).collect();
                for remove in removers {
                    remove();
                }
            }
        };
        for source in sources {
            if let Some(reason) = source.reason() {
                release();
                linked.abort(reason);
                break;
            }
            let target = linked.clone();
            let detach_all = Rc::clone(&detach);
            let remove = source.on_abort(move |reason| {
                let removers: Vec<_> = detach_all.borrow_mut().drain(..).collect();
                for remove in removers {
                    remove();
                }
                target.abort(reason.clone());
            });
            detach.borrow_mut().push(remove);
        }
        (linked, Box::new(release))
    }
}

/// An `aborted` error whose cause is the token's reason: `call aborted`.
pub fn aborted_because(reason: &ChordError, what: &str) -> ChordError {
    let mut error = ChordError::new(ChordErrorCode::Aborted, format!("{what}: {}", reason.message));
    error.details = Some(serde_json::json!({ "cause": reason.to_string() }));
    error
}

/// Awaits `future` unless `token` aborts first (`raceSignal`).
pub async fn race_cancel<T>(
    future: impl Future<Output = T>,
    token: &CancelToken,
) -> ChordResult<T> {
    if let Some(reason) = token.reason() {
        return Err(aborted_because(&reason, "call aborted"));
    }
    futures::pin_mut!(future);
    let abort = token.wait();
    futures::pin_mut!(abort);
    match futures::future::select(future, abort).await {
        futures::future::Either::Left((value, _)) => Ok(value),
        futures::future::Either::Right((reason, _)) => {
            Err(aborted_because(&reason, "call aborted"))
        }
    }
}

// ─── Settle ──────────────────────────────────────────────────────────────────

struct SettleInner<T> {
    value: RefCell<Option<T>>,
    wakers: RefCell<Vec<Waker>>,
    callbacks: RefCell<Vec<Callback<T>>>,
}

/// A value set once and awaited by many: a promise that is resolved from
/// outside. Cloning shares it.
pub struct Settle<T>(Rc<SettleInner<T>>);

impl<T> Clone for Settle<T> {
    fn clone(&self) -> Self {
        Self(Rc::clone(&self.0))
    }
}

impl<T> Default for Settle<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Settle<T> {
    /// Not settled yet.
    pub fn new() -> Self {
        Self(Rc::new(SettleInner {
            value: RefCell::new(None),
            wakers: RefCell::new(Vec::new()),
            callbacks: RefCell::new(Vec::new()),
        }))
    }

    /// Whether two handles share one value.
    pub fn ptr_eq(&self, other: &Settle<T>) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// Whether a value was set.
    pub fn is_settled(&self) -> bool {
        self.0.value.borrow().is_some()
    }

    /// Sets the value; returns false if it was already set.
    pub fn set(&self, value: T) -> bool {
        if self.0.value.borrow().is_some() {
            return false;
        }
        *self.0.value.borrow_mut() = Some(value);
        let callbacks: Vec<_> = self.0.callbacks.borrow_mut().drain(..).collect();
        if let Some(value) = self.0.value.borrow().as_ref() {
            for callback in callbacks {
                callback(value);
            }
        }
        for waker in self.0.wakers.borrow_mut().drain(..) {
            waker.wake();
        }
        true
    }

    /// Calls `callback` with the value once it is set (at once if it is).
    pub fn on_settled(&self, callback: impl FnOnce(&T) + 'static) {
        if let Some(value) = self.0.value.borrow().as_ref() {
            callback(value);
            return;
        }
        self.0.callbacks.borrow_mut().push(Box::new(callback));
    }
}

impl<T: Clone + 'static> Settle<T> {
    /// The value, if set.
    pub fn get(&self) -> Option<T> {
        self.0.value.borrow().clone()
    }

    /// Resolves with the value once set.
    pub fn wait(&self) -> impl Future<Output = T> + 'static {
        let inner = Rc::clone(&self.0);
        std::future::poll_fn(move |cx| match inner.value.borrow().clone() {
            Some(value) => Poll::Ready(value),
            None => {
                inner.wakers.borrow_mut().push(cx.waker().clone());
                Poll::Pending
            }
        })
    }
}

/// A settled-once outcome that is awaited for success or failure.
pub type Outcome = Settle<ChordResult<()>>;

// ─── Inflight ────────────────────────────────────────────────────────────────

struct InflightInner {
    count: Cell<usize>,
    idle: RefCell<Vec<Waker>>,
}

/// A count of running work with "wait until none is running". [`Inflight::begin`]
/// returns a guard; dropping it ends the work.
#[derive(Clone)]
pub struct Inflight(Rc<InflightInner>);

impl Default for Inflight {
    fn default() -> Self {
        Self::new()
    }
}

/// Ends one unit of [`Inflight`] work when dropped.
pub struct InflightGuard(Rc<InflightInner>);

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.0.count.set(self.0.count.get() - 1);
        if self.0.count.get() == 0 {
            for waker in self.0.idle.borrow_mut().drain(..) {
                waker.wake();
            }
        }
    }
}

impl Inflight {
    /// Nothing running.
    pub fn new() -> Self {
        Self(Rc::new(InflightInner {
            count: Cell::new(0),
            idle: RefCell::new(Vec::new()),
        }))
    }

    /// Starts one unit of work.
    pub fn begin(&self) -> InflightGuard {
        self.0.count.set(self.0.count.get() + 1);
        InflightGuard(Rc::clone(&self.0))
    }

    /// How many units are running.
    pub fn len(&self) -> usize {
        self.0.count.get()
    }

    /// True when nothing is running.
    pub fn is_empty(&self) -> bool {
        self.0.count.get() == 0
    }

    /// Resolves when nothing is running (also work started meanwhile).
    pub fn idle(&self) -> impl Future<Output = ()> + 'static {
        let inner = Rc::clone(&self.0);
        std::future::poll_fn(move |cx| {
            if inner.count.get() == 0 {
                Poll::Ready(())
            } else {
                inner.idle.borrow_mut().push(cx.waker().clone());
                Poll::Pending
            }
        })
    }
}

// ─── Clock and Runtime ───────────────────────────────────────────────────────

/// Time source and timers.
pub trait Clock {
    /// Milliseconds on a monotonic clock.
    fn now_ms(&self) -> f64;
    /// Resolves after `ms` milliseconds. Dropping the future cancels it.
    fn sleep(&self, ms: f64) -> LocalBoxFuture<'static, ()>;
}

struct Sleeper {
    deadline: f64,
    done: Settle<()>,
}

/// A clock that only moves when [`TestClock::advance`] is called.
#[derive(Default)]
pub struct TestClock {
    now: Cell<f64>,
    sleepers: RefCell<Vec<Sleeper>>,
}

impl TestClock {
    /// A clock at time zero.
    pub fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }

    /// Moves time forward and wakes every sleeper whose deadline passed, in
    /// deadline order.
    pub fn advance(&self, ms: f64) {
        let target = self.now.get() + ms;
        loop {
            let next = self
                .sleepers
                .borrow()
                .iter()
                .enumerate()
                .filter(|(_, s)| s.deadline <= target)
                .min_by(|a, b| a.1.deadline.total_cmp(&b.1.deadline))
                .map(|(i, _)| i);
            let Some(index) = next else { break };
            let sleeper = self.sleepers.borrow_mut().remove(index);
            self.now.set(sleeper.deadline.max(self.now.get()));
            sleeper.done.set(());
        }
        self.now.set(target);
    }

    /// How many timers are waiting.
    pub fn pending(&self) -> usize {
        self.sleepers.borrow().len()
    }
}

impl Clock for TestClock {
    fn now_ms(&self) -> f64 {
        self.now.get()
    }

    fn sleep(&self, ms: f64) -> LocalBoxFuture<'static, ()> {
        let done = Settle::new();
        if ms <= 0.0 {
            done.set(());
        } else {
            self.sleepers.borrow_mut().push(Sleeper {
                deadline: self.now.get() + ms,
                done: done.clone(),
            });
        }
        Box::pin(done.wait())
    }
}

/// The event loop a host runs on: a clock and a local spawner.
#[derive(Clone)]
pub struct Runtime {
    /// Time source.
    pub clock: Rc<dyn Clock>,
    spawner: Rc<dyn LocalSpawn>,
}

impl Runtime {
    /// A runtime over `clock` and `spawner` (for example a
    /// `futures::executor::LocalPool` spawner).
    pub fn new(clock: Rc<dyn Clock>, spawner: Rc<dyn LocalSpawn>) -> Self {
        Self { clock, spawner }
    }

    /// Runs `future` in the background. A refused spawn (executor gone) drops
    /// the work: the host is shutting down.
    pub fn spawn(&self, future: impl Future<Output = ()> + 'static) {
        let _ = self.spawner.spawn_local(future);
    }

    /// Runs `future` in the background and returns where its output arrives.
    pub fn spawn_with_result<T: Clone + 'static>(
        &self,
        future: impl Future<Output = T> + 'static,
    ) -> Settle<T> {
        let result = Settle::new();
        let target = result.clone();
        self.spawn(async move {
            target.set(future.await);
        });
        result
    }

    /// `future` within `ms`, or the error `on_timeout` builds. An infinite or
    /// non-positive-finite `ms` waits without a limit.
    pub async fn within<T>(
        &self,
        ms: f64,
        future: impl Future<Output = T>,
        on_timeout: impl FnOnce() -> ChordError,
    ) -> ChordResult<T> {
        if !ms.is_finite() {
            return Ok(future.await);
        }
        futures::pin_mut!(future);
        let timer = self.clock.sleep(ms);
        futures::pin_mut!(timer);
        match futures::future::select(future, timer).await {
            futures::future::Either::Left((value, _)) => Ok(value),
            futures::future::Either::Right(_) => Err(on_timeout()),
        }
    }
}

/// Polls `future` once without a waker that does anything: for tests and for
/// checking that something is (not yet) ready.
pub fn poll_once<F: Future + Unpin>(future: &mut F) -> Poll<F::Output> {
    let waker = futures::task::noop_waker();
    let mut cx = TaskContext::from_waker(&waker);
    Pin::new(future).poll(&mut cx)
}

#[cfg(test)]
mod tests {
    use futures::executor::LocalPool;

    use super::*;

    fn runtime() -> (LocalPool, Rc<TestClock>, Runtime) {
        let pool = LocalPool::new();
        let clock = TestClock::new();
        let rt = Runtime::new(
            Rc::clone(&clock) as Rc<dyn Clock>,
            Rc::new(pool.spawner()),
        );
        (pool, clock, rt)
    }

    fn gone() -> ChordError {
        ChordError::new(ChordErrorCode::Gone, "gone")
    }

    #[test]
    fn cancel_tokens_notify_once_and_keep_the_first_reason() {
        let token = CancelToken::new();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&seen);
        let _ = token.on_abort(move |r| sink.borrow_mut().push(r.message.clone()));
        token.abort(gone());
        token.abort(ChordError::new(ChordErrorCode::Aborted, "later"));
        assert_eq!(*seen.borrow(), ["gone"]);
        assert_eq!(token.reason().unwrap().code, ChordErrorCode::Gone);
        // A listener added after the abort runs at once.
        let late = Rc::new(Cell::new(false));
        let flag = Rc::clone(&late);
        let _ = token.on_abort(move |_| flag.set(true));
        assert!(late.get());
    }

    #[test]
    fn a_removed_listener_does_not_run() {
        let token = CancelToken::new();
        let ran = Rc::new(Cell::new(false));
        let flag = Rc::clone(&ran);
        let remove = token.on_abort(move |_| flag.set(true));
        remove();
        token.abort(gone());
        assert!(!ran.get());
    }

    #[test]
    fn linked_tokens_follow_the_first_source_until_released() {
        let a = CancelToken::new();
        let b = CancelToken::new();
        let (linked, release) = CancelToken::linked(&[a.clone(), b.clone()]);
        b.abort(gone());
        assert_eq!(linked.reason().unwrap().code, ChordErrorCode::Gone);

        let c = CancelToken::new();
        let (second, release_second) = CancelToken::linked(std::slice::from_ref(&c));
        release_second();
        c.abort(gone());
        assert!(!second.aborted(), "a released link stops following");
        release();

        let already = CancelToken::new();
        already.abort(gone());
        let (immediate, _) = CancelToken::linked(&[already]);
        assert!(immediate.aborted());
    }

    #[test]
    fn race_cancel_loses_to_an_abort() {
        let (mut pool, _, _) = runtime();
        let token = CancelToken::new();
        let never = std::future::pending::<()>();
        let outcome = Rc::new(RefCell::new(None));
        let sink = Rc::clone(&outcome);
        let racing = token.clone();
        futures::task::LocalSpawnExt::spawn_local(
            &pool.spawner(),
            async move {
                *sink.borrow_mut() = Some(race_cancel(never, &racing).await);
            },
        )
        .unwrap();
        pool.run_until_stalled();
        assert!(outcome.borrow().is_none());
        token.abort(gone());
        pool.run_until_stalled();
        let result = outcome.borrow_mut().take().unwrap();
        assert_eq!(result.unwrap_err().code, ChordErrorCode::Aborted);
    }

    #[test]
    fn settle_wakes_every_waiter_once() {
        let (mut pool, _, rt) = runtime();
        let settle: Settle<u32> = Settle::new();
        let log = Rc::new(RefCell::new(Vec::new()));
        for name in ["a", "b"] {
            let wait = settle.wait();
            let sink = Rc::clone(&log);
            rt.spawn(async move {
                let value = wait.await;
                sink.borrow_mut().push((name, value));
            });
        }
        pool.run_until_stalled();
        assert!(log.borrow().is_empty());
        assert!(settle.set(7));
        assert!(!settle.set(8));
        pool.run_until_stalled();
        assert_eq!(*log.borrow(), [("a", 7), ("b", 7)]);
        assert_eq!(settle.get(), Some(7));
    }

    #[test]
    fn inflight_idles_when_the_last_guard_drops() {
        let (mut pool, _, rt) = runtime();
        let inflight = Inflight::new();
        let first = inflight.begin();
        let second = inflight.begin();
        let done = Rc::new(Cell::new(false));
        let flag = Rc::clone(&done);
        let idle = inflight.idle();
        rt.spawn(async move {
            idle.await;
            flag.set(true);
        });
        pool.run_until_stalled();
        drop(first);
        pool.run_until_stalled();
        assert!(!done.get());
        drop(second);
        pool.run_until_stalled();
        assert!(done.get());
        assert!(inflight.is_empty());
    }

    #[test]
    fn the_test_clock_wakes_sleepers_in_deadline_order() {
        let (mut pool, clock, rt) = runtime();
        let log = Rc::new(RefCell::new(Vec::new()));
        for (name, ms) in [("late", 200.0), ("early", 100.0)] {
            let sleep = clock.sleep(ms);
            let sink = Rc::clone(&log);
            rt.spawn(async move {
                sleep.await;
                sink.borrow_mut().push(name);
            });
        }
        pool.run_until_stalled();
        clock.advance(99.0);
        pool.run_until_stalled();
        assert!(log.borrow().is_empty());
        clock.advance(200.0);
        pool.run_until_stalled();
        assert_eq!(*log.borrow(), ["early", "late"]);
        assert_eq!(clock.now_ms(), 299.0);
    }

    #[test]
    fn within_times_out_and_passes_results_through() {
        let (mut pool, clock, rt) = runtime();
        let timed_out = Rc::new(RefCell::new(None));
        let sink = Rc::clone(&timed_out);
        let runner = rt.clone();
        rt.spawn(async move {
            let result = runner
                .within(50.0, std::future::pending::<()>(), || {
                    ChordError::new(ChordErrorCode::Unavailable, "slow")
                })
                .await;
            *sink.borrow_mut() = Some(result);
        });
        pool.run_until_stalled();
        assert!(timed_out.borrow().is_none());
        clock.advance(50.0);
        pool.run_until_stalled();
        assert_eq!(
            timed_out.borrow().as_ref().unwrap().as_ref().unwrap_err().message,
            "slow"
        );

        let ok = Rc::new(RefCell::new(None));
        let sink = Rc::clone(&ok);
        let runner = rt.clone();
        rt.spawn(async move {
            *sink.borrow_mut() = Some(
                runner
                    .within(f64::INFINITY, async { 3 }, gone)
                    .await,
            );
        });
        pool.run_until_stalled();
        assert_eq!(ok.borrow().as_ref().unwrap().as_ref().unwrap(), &3);
    }
}
