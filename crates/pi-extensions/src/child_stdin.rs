//! Writable end of a spawned child's stdin for `node:child_process`.
//!
//! The JS shim calls `child.stdin.write()` synchronously, but a
//! `tokio::process::ChildStdin` is async, so writes go through an unbounded
//! channel to one writer task that owns the pipe. Ending the stream drops the
//! sender; the task then drops the pipe and the child sees EOF.

use parking_lot::Mutex;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

/// Handle on a child's stdin pipe, or an inert one when stdin is not piped.
pub(crate) struct ChildStdinWriter {
    tx: Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
}

impl ChildStdinWriter {
    /// A writer for a child whose stdin is `/dev/null`: every write fails.
    pub(crate) fn closed() -> Self {
        Self {
            tx: Mutex::new(None),
        }
    }

    /// Start the writer task for a piped stdin.
    pub(crate) fn spawn(mut stdin: tokio::process::ChildStdin) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
        tokio::spawn(async move {
            while let Some(bytes) = rx.recv().await {
                // A child that exited closes the pipe; later writes are dropped.
                if stdin.write_all(&bytes).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        Self {
            tx: Mutex::new(Some(tx)),
        }
    }

    /// Queue bytes for the child. `false` when stdin is closed or not piped.
    pub(crate) fn write(&self, bytes: Vec<u8>) -> bool {
        match self.tx.lock().as_ref() {
            Some(tx) => tx.send(bytes).is_ok(),
            None => false,
        }
    }

    /// Close stdin once everything queued has been written.
    pub(crate) fn end(&self) {
        self.tx.lock().take();
    }
}
