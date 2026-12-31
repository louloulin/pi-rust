//! Serializes `edit` and `write` of one file within the process. Port of `tools/file-mutation-queue.ts`.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;
use pi_chord::context::Context;

use super::env::throw;
use crate::env::{ExecutionEnv, FileErrorCode};
use crate::error::Result;

type Queues = Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>;

/// The mutex of each file being mutated, keyed by file system id and canonical path. Tokio's mutex wakes waiters in
/// the order they began waiting, which is the order of the TypeScript promise chain.
static QUEUES: LazyLock<Queues> = LazyLock::new(|| Mutex::new(HashMap::new()));

async fn mutation_key(env: &dyn ExecutionEnv, path: &str, context: &Context) -> Result<String> {
    let absolute = env.absolute_path(path, context).await.map_err(throw)?;
    Ok(format!(
        "{}\0{}",
        env.id(),
        canonical(env, &absolute, context).await?
    ))
}

fn is_separator(c: char) -> bool {
    c == '/' || c == '\\'
}

/// The canonical path; for a file that does not exist yet, its canonical parent joined with its name, so a `write`
/// that creates a file and a later mutation of it share one key even under a symlinked directory.
async fn canonical(env: &dyn ExecutionEnv, absolute: &str, context: &Context) -> Result<String> {
    let mut current = absolute.to_owned();
    let mut names: Vec<String> = Vec::new();
    let mut base = loop {
        match env.canonical_path(&current, context).await {
            Ok(path) => break path,
            Err(error) if error.code == FileErrorCode::NotSupported => break current.clone(),
            Err(error) if error.code != FileErrorCode::NotFound => return Err(throw(error)),
            Err(_) => {}
        }
        // The file system splits the path, so a name may contain characters that are separators elsewhere.
        let parent = env
            .join_path(&[current.clone(), "..".to_owned()], context)
            .await
            .map_err(throw)?;
        if parent == current || !current.starts_with(&parent) {
            break current.clone();
        }
        let skip =
            parent.len() + usize::from(!parent.chars().next_back().is_some_and(is_separator));
        names.push(current.get(skip..).unwrap_or("").to_owned());
        current = parent;
    };
    for name in names.into_iter().rev() {
        base = env.join_path(&[base, name], context).await.map_err(throw)?;
    }
    Ok(base)
}

/// Removes the file's entry once nobody holds or awaits it.
struct Slot {
    key: String,
    lock: Arc<tokio::sync::Mutex<()>>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut queues = QUEUES.lock();
        // The map and this slot hold one reference each; any more is a waiter.
        if queues
            .get(&self.key)
            .is_some_and(|entry| Arc::strong_count(entry) == 2)
        {
            queues.remove(&self.key);
        }
    }
}

/// Serialize `edit` and `write` mutations of one file within this process: same file system id and canonical path,
/// whichever environment object the call got. Other files, and other file systems, never wait. Concurrent calls on one
/// file run in the order their keys resolve. Not a lock against `bash` or other processes.
pub async fn with_file_mutation_queue<T, F, Fut>(
    env: &dyn ExecutionEnv,
    path: &str,
    run: F,
    context: &Context,
) -> Result<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let key = mutation_key(env, path, context).await?;
    // Take the slot without awaiting in between, so no other call can take it first.
    let lock = QUEUES.lock().entry(key.clone()).or_default().clone();
    let slot = Slot { key, lock };
    let guard = slot.lock.lock().await;
    let result = run().await;
    drop(guard);
    drop(slot);
    result
}
