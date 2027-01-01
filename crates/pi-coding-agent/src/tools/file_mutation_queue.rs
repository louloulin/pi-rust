//! Serialize concurrent file mutations against the same path.
//!
//! Mirrors [`withFileMutationQueue`](https://github.com/badlogic/pi-mono/blob/main/packages/coding-agent/src/core/tools/file-mutation-queue.ts):
//! operations for different paths still run in parallel, but two operations on
//! the same path (or its symlink target) are serialized so a parallel `edit`
//! + `write` pair cannot both observe the same pre-write state.
//!
//! # Algorithm
//!
//! The queue is keyed by [`resolve_key`], which prefers `realpath` so symlink
//! aliases share a queue. A path that does not yet exist (e.g. the first
//! `write` to a fresh file) falls back to a normalized absolute path so a
//! subsequent edit on the same path joins the same queue even though
//! `realpath` failed.
//!
//! A global map holds one `tokio::sync::Mutex` per key with a count of the
//! callers using it. Each call registers (count + 1), locks the mutex (tokio
//! mutexes queue waiters in FIFO order), runs the closure, then unregisters;
//! the last caller removes the entry.
//!
//! The previous design chained callers through `Notify::notify_waiters`, which
//! stores no permit: a release that ran before the next caller reached
//! `notified().await` was lost and the waiter hung. It also stranded every later
//! caller when a waiter was dropped before its turn. A mutex has neither
//! problem: its state lives in the lock, and a dropped waiter just leaves the queue.
//!
//! ```no_run
//! use pi_coding_agent::tools::file_mutation_queue::with_file_mutation_queue;
//!
//! # async fn demo() {
//! with_file_mutation_queue("/tmp/example.txt", async {
//!     std::fs::write("/tmp/example.txt", "hello").unwrap();
//! }).await;
//! # }
//! ```

#![cfg(not(target_arch = "wasm32"))]

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use tokio::sync::Mutex;

struct Entry {
    lock: Arc<Mutex<()>>,
    /// Callers that registered and have not finished or been dropped.
    users: usize,
}

/// Run `f` while holding the per-path mutation lock.
///
/// Two concurrent calls on the same `file_path` (or symlinks resolving to it)
/// are serialized in arrival order; calls on different paths run in parallel.
/// The lock is released after `f` resolves, panics, or the returned future is
/// dropped (also while still waiting), so one failed caller never blocks the path.
pub async fn with_file_mutation_queue<F, T>(file_path: &str, f: F) -> T
where
    F: Future<Output = T>,
{
    // `realpath` failing for a reason other than a missing path (e.g.
    // `EACCES` on a parent) still needs a per-file key: fall back to the
    // normalized absolute path, so unrelated files never share one queue
    // and the operation itself reports the real error.
    let key = resolve_key(file_path).unwrap_or_else(|_| absolute_key(Path::new(file_path)));

    let (registration, lock) = register(key);
    let _held = lock.lock_owned().await;
    let result = f.await;
    drop(_held);
    drop(registration);
    result
}

/// Unregisters the caller when dropped and removes the entry after the last one.
struct Registration {
    key: String,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut map = queues().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = map.get_mut(&self.key) {
            entry.users -= 1;
            if entry.users == 0 {
                map.remove(&self.key);
            }
        }
    }
}

fn register(key: String) -> (Registration, Arc<Mutex<()>>) {
    let mut map = queues().lock().unwrap_or_else(|e| e.into_inner());
    let entry = map.entry(key.clone()).or_insert_with(|| Entry {
        lock: Arc::new(Mutex::new(())),
        users: 0,
    });
    entry.users += 1;
    (Registration { key }, entry.lock.clone())
}

fn queues() -> &'static StdMutex<HashMap<String, Entry>> {
    static QUEUES: OnceLock<StdMutex<HashMap<String, Entry>>> = OnceLock::new();
    QUEUES.get_or_init(|| StdMutex::new(HashMap::new()))
}

/// Resolve `file_path` to a stable key shared by every path that points at
/// the same file. `realpath` resolves symlinks; when the file does not yet
/// exist (`realpath` returns `ENOENT`/`ENOTDIR`) we fall back to an absolute,
/// `./`- and `..`-collapsed path so a fresh `write` and a later `edit`
/// collapse onto the same queue.
fn resolve_key(file_path: &str) -> std::io::Result<String> {
    let path = Path::new(file_path);
    match std::fs::canonicalize(path) {
        Ok(resolved) => Ok(resolved.to_string_lossy().into_owned()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(absolute_key(path))
        }
        Err(error) => Err(error),
    }
}

/// Absolute, `.`/`..`-collapsed form of `path`, used when `realpath` cannot
/// answer.
fn absolute_key(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    normalize_path(&absolute)
}

/// Collapse `.` / `..` segments without touching the filesystem. Used as the
/// fallback key when the path does not yet exist.
fn normalize_path(path: &Path) -> String {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() {
                    out.push(component);
                }
            }
            other => out.push(other),
        }
    }
    out.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// Many tasks on one path, on a multi-thread runtime: with the old `notify_waiters`
    /// chain a release landing before the next caller awaited was lost and a caller hung.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stress_same_path_never_hangs_and_never_overlaps() {
        let dir = std::env::temp_dir().join(format!("fmq-stress-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.txt").to_string_lossy().into_owned();
        let inside = Arc::new(AtomicUsize::new(0));
        let total = Arc::new(AtomicUsize::new(0));
        let tasks: Vec<_> = (0..400)
            .map(|i| {
                let (path, inside, total) = (path.clone(), inside.clone(), total.clone());
                tokio::spawn(async move {
                    with_file_mutation_queue(&path, async {
                        assert_eq!(inside.fetch_add(1, Ordering::SeqCst), 0, "overlap");
                        if i % 7 == 0 {
                            tokio::task::yield_now().await;
                        }
                        inside.fetch_sub(1, Ordering::SeqCst);
                        total.fetch_add(1, Ordering::SeqCst);
                    })
                    .await
                })
            })
            .collect();
        tokio::time::timeout(Duration::from_secs(20), async {
            for t in tasks {
                t.await.unwrap();
            }
        })
        .await
        .expect("queue hung");
        assert_eq!(total.load(Ordering::SeqCst), 400);
        assert!(!queues()
            .lock()
            .unwrap()
            .contains_key(&resolve_key(&path).unwrap()));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A waiter dropped before its turn must not strand the callers behind it.
    #[tokio::test]
    async fn dropped_waiter_does_not_block_later_callers() {
        let path = "/tmp/fmq-dropped-waiter-nonexistent.txt";
        let holder = tokio::spawn(with_file_mutation_queue(path, async {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }));
        tokio::time::sleep(Duration::from_millis(10)).await;
        let waiter = tokio::spawn(with_file_mutation_queue(path, async {}));
        tokio::time::sleep(Duration::from_millis(10)).await;
        let last = tokio::spawn(with_file_mutation_queue(path, async { 7 }));
        waiter.abort();
        let value = tokio::time::timeout(Duration::from_secs(5), last)
            .await
            .expect("later caller hung")
            .unwrap();
        assert_eq!(value, 7);
        holder.await.unwrap();
    }
}
