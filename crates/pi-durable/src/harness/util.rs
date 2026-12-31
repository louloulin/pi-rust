//! Shared helpers of the harness layer. Port of `harness/util.ts`.

use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::FutureExt;
use parking_lot::Mutex;
use pi_chord::context::{await_with_context, Context};
use tokio::sync::oneshot;

use crate::error::{Error, Result};
use crate::session::Session;
use crate::types::{Cursor, Page};

type Waiter<T> = (u64, oneshot::Sender<Result<T>>);

struct WaitersInner<K, T> {
    sets: Mutex<HashMap<K, Vec<Waiter<T>>>>,
    next: AtomicU64,
}

/// Pending waits by key. Each settles once: through `resolve`, `reject_all`, or cancellation of its context.
pub struct Waiters<K, T> {
    inner: Arc<WaitersInner<K, T>>,
}

impl<K, T> Clone for Waiters<K, T> {
    fn clone(&self) -> Self {
        Waiters {
            inner: self.inner.clone(),
        }
    }
}

impl<K: Eq + Hash + Clone + Send + 'static, T: Clone + Send + 'static> Default for Waiters<K, T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Eq + Hash + Clone + Send + 'static, T: Clone + Send + 'static> Waiters<K, T> {
    /// No waiters.
    pub fn new() -> Self {
        Waiters {
            inner: Arc::new(WaitersInner {
                sets: Mutex::new(HashMap::new()),
                next: AtomicU64::new(1),
            }),
        }
    }

    /// Register a wait; the future settles with `resolve`, `reject_all`, or the cancelled context. Registration
    /// happens now, not at first poll.
    pub fn add(&self, key: K, context: &Context) -> BoxFuture<'static, Result<T>> {
        if let Some(signal) = context.abort_signal() {
            if let Some(reason) = signal.reason() {
                return futures::future::ready(Err(Error::Aborted(
                    pi_chord::context::AbortError::new(reason),
                )))
                .boxed();
            }
        }
        let (sender, receiver) = oneshot::channel();
        let id = self.inner.next.fetch_add(1, Ordering::Relaxed);
        self.inner
            .sets
            .lock()
            .entry(key.clone())
            .or_default()
            .push((id, sender));
        let inner = self.inner.clone();
        let context = context.clone();
        async move {
            let mut receiver = receiver;
            match await_with_context(&mut receiver, &context).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err(Error::msg("Wait was dropped")),
                Err(error) => {
                    // A result settled before the waiter was polled again wins over a cancellation that arrived too:
                    // a wait a task holds ends with the Session's failure, not as cancelled by the signal the close
                    // raises right after it.
                    if let Ok(result) = receiver.try_recv() {
                        return result;
                    }
                    let mut sets = inner.sets.lock();
                    if let Some(set) = sets.get_mut(&key) {
                        set.retain(|(candidate, _)| *candidate != id);
                        if set.is_empty() {
                            sets.remove(&key);
                        }
                    }
                    Err(Error::Aborted(error))
                }
            }
        }
        .boxed()
    }

    /// The keys with pending waits.
    pub fn keys(&self) -> Vec<K> {
        self.inner.sets.lock().keys().cloned().collect()
    }

    /// Settle every wait on `key` with `value`.
    pub fn resolve(&self, key: &K, value: T) {
        let set = self.inner.sets.lock().remove(key);
        for (_, sender) in set.into_iter().flatten() {
            let _ = sender.send(Ok(value.clone()));
        }
    }

    /// Reject every wait.
    pub fn reject_all(&self, error: Error) {
        let sets: Vec<_> = self.inner.sets.lock().drain().collect();
        for (_, set) in sets {
            for (_, sender) in set {
                let _ = sender.send(Err(error.clone()));
            }
        }
    }
}

/// Every item of a paginated scan, in page order.
pub async fn scan_all<T, F, Fut>(mut scan: F) -> Result<Vec<T>>
where
    F: FnMut(Option<Cursor>) -> Fut,
    Fut: Future<Output = Result<Page<T>>>,
{
    let mut items = Vec::new();
    let mut cursor: Option<Cursor> = None;
    loop {
        let page = scan(cursor.take()).await?;
        items.extend(page.items);
        match page.next {
            Some(next) => cursor = Some(next),
            None => return Ok(items),
        }
    }
}

/// What a closed Harness rejects with: `SessionFailed` with the cause when it closed because the Session failed.
pub fn closed_error(session: &Session) -> Error {
    match session.failure() {
        Some(error @ Error::SessionFailed(_)) => error,
        Some(error) => Error::SessionFailed(Arc::new(error)),
        None => Error::msg("Harness is closed"),
    }
}
