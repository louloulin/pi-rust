//! A watcher running in the daemon (port of `watch.ts`): Durable's `NodeFileWatcher` next to the files. When the
//! connection is lost, it is opened again once the connection can be started again, and reports `overflow`.

use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use pi_chord::context::{AbortController, Context};
use pi_durable::env::{
    FileError, FileErrorCode, FileWatcher, WatchCallback, WatchChange, WatchMode, WatchTarget,
};
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;

use crate::connection::{Connection, EventCallback, RemoteError, RequestOptions};
use crate::errors::remote_to_file_error;

/// How the daemon watches, like `NodeExecutionEnv`'s `NodeWatchOptions`.
#[derive(Clone, Copy, Default, Debug)]
pub struct RemoteWatchOptions {
    /// Force a mode; by default Windows and file systems that do not report remote changes poll.
    pub mode: Option<WatchMode>,
    /// Interval between snapshots in `polling` mode; default 2000 ms.
    pub poll_interval_ms: Option<u64>,
    /// Most directories one watcher covers; default 10,000.
    pub max_directories: Option<u64>,
}

const RECONNECT_FIRST: Duration = Duration::from_millis(1000);
const RECONNECT_MAX: Duration = Duration::from_millis(30_000);

struct Inner {
    connection: Arc<Connection>,
    targets: Vec<WatchTarget>,
    on_change: WatchCallback,
    options: RemoteWatchOptions,
    mode: Mutex<WatchMode>,
    closed: AtomicBool,
    controller: Mutex<Option<AbortController>>,
    task: Mutex<Option<JoinHandle<()>>>,
    wake: Notify,
}

pub struct RemoteWatcher {
    inner: Arc<Inner>,
}

impl Inner {
    fn deliver(&self, change: WatchChange) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        // A throwing callback must not stop watching.
        let _ = catch_unwind(AssertUnwindSafe(|| (self.on_change)(change)));
    }

    fn request_json(&self) -> Value {
        let targets: Vec<Value> = self
            .targets
            .iter()
            .map(|target| {
                json!({
                    "path": target.path,
                    "recursive": target.recursive,
                    "exclude": {
                        "hidden": target.exclude.as_ref().is_some_and(|exclude| exclude.hidden),
                        "names": target.exclude.as_ref().map(|exclude| exclude.names.clone()).unwrap_or_default(),
                    },
                })
            })
            .collect();
        let mut request = json!({ "targets": targets });
        if let Some(mode) = self.options.mode {
            request["mode"] = json!(if mode == WatchMode::Polling {
                "polling"
            } else {
                "native"
            });
        }
        if let Some(value) = self.options.poll_interval_ms {
            request["pollIntervalMs"] = json!(value);
        }
        if let Some(value) = self.options.max_directories {
            request["maxDirectories"] = json!(value);
        }
        request
    }
}

/// Open the daemon's watcher; resolves once it reports coverage.
async fn start(inner: &Arc<Inner>) -> Result<(), RemoteError> {
    let (ready_tx, ready_rx) = oneshot::channel::<Result<(), RemoteError>>();
    let ready_tx = Arc::new(Mutex::new(Some(ready_tx)));
    let ready = Arc::new(AtomicBool::new(false));
    let controller = AbortController::new();
    *inner.controller.lock().unwrap() = Some(controller.clone());
    let on_event: EventCallback = {
        let inner = inner.clone();
        let ready_tx = ready_tx.clone();
        let ready = ready.clone();
        Arc::new(
            move |event: &Value, _payload: &[u8]| match event["kind"].as_str() {
                Some("ready") => {
                    ready.store(true, Ordering::SeqCst);
                    *inner.mode.lock().unwrap() = if event["mode"].as_str() == Some("polling") {
                        WatchMode::Polling
                    } else {
                        WatchMode::Native
                    };
                    if let Some(tx) = ready_tx.lock().unwrap().take() {
                        let _ = tx.send(Ok(()));
                    }
                }
                Some("change") => {
                    if event["mode"].as_str() == Some("polling") {
                        *inner.mode.lock().unwrap() = WatchMode::Polling;
                    }
                    if event["overflow"].as_bool() == Some(true) {
                        inner.deliver(WatchChange::Overflow);
                    } else {
                        let paths = event["paths"]
                            .as_array()
                            .map(|list| {
                                list.iter()
                                    .filter_map(|p| p.as_str().map(str::to_owned))
                                    .collect()
                            })
                            .unwrap_or_default();
                        inner.deliver(WatchChange::Paths(paths));
                    }
                }
                Some("error") => {
                    let code = if event["code"].as_str() == Some("permission_denied") {
                        FileErrorCode::PermissionDenied
                    } else {
                        FileErrorCode::Invalid
                    };
                    let message = event["message"]
                        .as_str()
                        .unwrap_or("watch failed")
                        .to_owned();
                    inner.deliver(WatchChange::Error(FileError::new(code, message, None)));
                    inner.closed.store(true, Ordering::SeqCst);
                }
                _ => {}
            },
        )
    };
    let task = {
        let inner = inner.clone();
        let ready_tx = ready_tx.clone();
        let ready = ready.clone();
        tokio::spawn(async move {
            let result = inner
                .connection
                .request(
                    "watch",
                    inner.request_json(),
                    RequestOptions {
                        signal: Some(controller.signal()),
                        on_event: Some(on_event),
                        ..Default::default()
                    },
                )
                .await;
            if !ready.load(Ordering::SeqCst) {
                let error = match result {
                    Err(error) => error,
                    Ok(_) => {
                        RemoteError::new("unknown", "watch ended before coverage was established")
                    }
                };
                if let Some(tx) = ready_tx.lock().unwrap().take() {
                    let _ = tx.send(Err(error));
                }
                return;
            }
            let Err(error) = result else { return };
            if inner.closed.load(Ordering::SeqCst) {
                return;
            }
            if error.is_lost() {
                reconnect(inner).await;
                return;
            }
            inner.deliver(WatchChange::Error(remote_to_file_error(&error, None)));
            inner.closed.store(true, Ordering::SeqCst);
        })
    };
    *inner.task.lock().unwrap() = Some(task);
    ready_rx
        .await
        .unwrap_or_else(|_| Err(RemoteError::lost("pi-env connection lost")))
}

fn reconnect(inner: Arc<Inner>) -> Pin<Box<dyn Future<Output = ()> + Send>> {
    Box::pin(reconnect_loop(inner))
}

async fn reconnect_loop(inner: Arc<Inner>) {
    let mut delay = RECONNECT_FIRST;
    while !inner.closed.load(Ordering::SeqCst) {
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = inner.wake.notified() => {}
        }
        if inner.closed.load(Ordering::SeqCst) {
            return;
        }
        match start(&inner).await {
            Ok(()) => {
                // Changes while disconnected were not seen.
                inner.deliver(WatchChange::Overflow);
                return;
            }
            Err(error) if error.is_lost() => {
                delay = (delay * 2).min(RECONNECT_MAX);
            }
            Err(error) => {
                inner.deliver(WatchChange::Error(remote_to_file_error(&error, None)));
                inner.closed.store(true, Ordering::SeqCst);
                return;
            }
        }
    }
}

impl RemoteWatcher {
    /// Watch `targets` (resolved paths); fails if coverage cannot be established.
    pub async fn open(
        connection: Arc<Connection>,
        targets: Vec<WatchTarget>,
        on_change: WatchCallback,
        options: RemoteWatchOptions,
    ) -> Result<RemoteWatcher, RemoteError> {
        let inner = Arc::new(Inner {
            connection,
            targets,
            on_change,
            options,
            mode: Mutex::new(WatchMode::Native),
            closed: AtomicBool::new(false),
            controller: Mutex::new(None),
            task: Mutex::new(None),
            wake: Notify::new(),
        });
        start(&inner).await?;
        Ok(RemoteWatcher { inner })
    }
}

#[async_trait]
impl FileWatcher for RemoteWatcher {
    fn mode(&self) -> WatchMode {
        *self.inner.mode.lock().unwrap()
    }

    async fn close(&self, _context: &Context) {
        if self.inner.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.inner.wake.notify_one();
        if let Some(controller) = self.inner.controller.lock().unwrap().as_ref() {
            controller.abort("watcher closed");
        }
        let task = self.inner.task.lock().unwrap().take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }
}
