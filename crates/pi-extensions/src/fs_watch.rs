//! `fs.watch` — the `FSWatcher` an extension gets back from `node:fs`,
//! and the kernel watcher underneath it.
//!
//! # What is Rust's and what is JS's
//!
//! The split is [`crate::web_socket`]'s, for the same reason: a watcher
//! is a *resource*, not a value. The kernel stream, its thread and the
//! per-platform event source are `notify`'s — inotify on Linux, FSEvents
//! on macOS, `ReadDirectoryChangesW` on Windows, each with its own
//! unsafe-internals crate that this host must not reach into. What lives
//! here is the part that has to exist anyway: a queue a JS `await` can
//! drain, the `notify::Event` → node's two-event-type translation, and
//! the base-name / relative-path rule node applies.
//!
//! What stays in the prelude's `node:fs` fragment is everything that is
//! only observable as a live JS value: the `FSWatcher` prototype shape
//! (its four methods are *enumerable* on node, which a `class` body
//! cannot produce), the `encoding` option deciding string vs `Buffer`
//! filenames, and the `AbortSignal` wiring.
//!
//! # Why the events are polled and not pushed
//!
//! The host is a single-threaded engine: Rust cannot call a JS listener
//! from the notify thread without re-entering the runtime mid-await. So
//! one thread per watcher owns the `notify::RecommendedWatcher` and parks
//! on a command channel for its lifetime, the platform backend pushes
//! translated events into an unbounded channel from whatever thread
//! `notify` calls back on, and the prelude runs one
//! `await host_fs_watch_next(handle)` loop per watcher. That is the shape
//! `WebSocket` uses — one thread that nothing else multiplexes with.
//!
//! # Two rules that are node's, not `notify`'s
//!
//! * **Which path is reported.** Non-recursive watches report the
//!   watched entry itself and its immediate children, each by base name;
//!   recursive watches report the path *relative* to the watched
//!   directory. Measured on node v24.16.0: `sub/c.txt` under
//!   `{ recursive: true }`, `sub` alone without it.
//! * **Which event type is reported.** Node has exactly two: `rename`
//!   for a name appearing, vanishing or moving, and `change` for
//!   contents or metadata. `notify`'s finer `Create` / `Remove` /
//!   `Modify(Name)` hierarchy folds into `rename` and everything else
//!   into `change`; `Access` has no node spelling and is dropped rather
//!   than reported as one of the two.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use notify::event::{EventKind, ModifyKind};
use notify::{RecursiveMode, Watcher as _};
use parking_lot::Mutex as ParkingMutex;
use serde_json::{json, Value};
use tokio::sync::mpsc as tokio_mpsc;
use tokio::sync::Mutex as TokioMutex;

/// What JS asks the watcher thread to do.
#[derive(Debug)]
enum Command {
    /// Drop the `notify` watcher. The thread then returns and the kernel
    /// stream closes with it.
    Close,
}

/// One observation, as the JS `FSWatcher` sees it.
#[derive(Debug)]
enum WatchEvent {
    /// A `'change'` event: node's `(eventType, filename)` pair. The
    /// filename is the raw platform bytes so the JS side can render it
    /// through the caller's `encoding` — a string in the common case, a
    /// `Buffer` under `{ encoding: "buffer" }`.
    Change {
        event_type: &'static str,
        filename: Option<OsString>,
    },
    /// A failure `notify` reported while the watch was live. Already the
    /// JSON envelope the prelude turns back into a node `Error`.
    Failed(Value),
    /// The watcher was closed from JS. The pump loop emits `'close'` and
    /// stops.
    Closed,
}

impl WatchEvent {
    fn to_json(&self) -> Value {
        match self {
            WatchEvent::Change {
                event_type,
                filename,
            } => json!({
                "kind": "change",
                "eventType": event_type,
                "filename": filename
                    .as_ref()
                    .map(|name| BASE64.encode(name.as_encoded_bytes())),
            }),
            WatchEvent::Failed(failure) => failure.clone(),
            WatchEvent::Closed => json!({ "kind": "closed" }),
        }
    }
}

/// One open watch.
struct Watch {
    /// Ask the thread to drop the `notify` watcher.
    commands: Sender<Command>,
    /// Events the pump loop drains. Owned behind a `tokio` mutex so one
    /// `host_fs_watch_next` await holds it and a second cannot race it.
    events: TokioMutex<tokio_mpsc::UnboundedReceiver<WatchEvent>>,
    /// A clone of the event sender, used to post [`WatchEvent::Closed`]
    /// and wake a pending `next` when the watch is closed.
    events_tx: tokio_mpsc::UnboundedSender<WatchEvent>,
}

impl Watch {
    fn close(&self) {
        let _ = self.commands.send(Command::Close);
        let _ = self.events_tx.send(WatchEvent::Closed);
    }
}

/// Every live watch, keyed by the handle JS holds.
///
/// A handle of 0 is never issued: JS reads a missing slot as "absent", so
/// the counter's first answer is 1 — the same convention
/// [`crate::web_socket::SocketStore`] uses.
#[derive(Default)]
pub(crate) struct WatchStore {
    next: AtomicU64,
    inner: ParkingMutex<HashMap<u64, Arc<Watch>>>,
}

impl WatchStore {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn insert(&self, watch: Watch) -> u64 {
        let handle = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.inner.lock().insert(handle, Arc::new(watch));
        handle
    }

    fn get(&self, handle: u64) -> Option<Arc<Watch>> {
        self.inner.lock().get(&handle).cloned()
    }

    fn remove(&self, handle: u64) -> Option<Arc<Watch>> {
        self.inner.lock().remove(&handle)
    }

    /// Close every live watch. Called from [`crate::host::Inner::drop`] so
    /// a kernel stream cannot outlive the host that opened it.
    pub(crate) fn abort_all(&self) {
        let watches: Vec<Arc<Watch>> = self.inner.lock().drain().map(|(_, watch)| watch).collect();
        for watch in watches {
            watch.close();
        }
    }
}

/// Open one watch and file it in the store, or answer node's refusal.
///
/// The path arrives already decoded from a `file://` URL, by the same
/// `node_arg_path` the other `fs.*` ops use, so a `URL` argument and a
/// string one name the same directory.
pub(crate) fn open(store: &WatchStore, path: &Path, recursive: bool) -> Result<u64, Value> {
    let handle = start(path, recursive)?;
    Ok(store.insert(handle))
}

fn start(path: &Path, recursive: bool) -> Result<Watch, Value> {
    let owned = path.to_string_lossy().into_owned();
    // Node reports the missing path as `ENOENT` before any platform
    // watcher is created, and `notify`'s own refusal for a missing path
    // is a generic error whose message does not match. The check is also
    // what keeps the ack channel below from carrying a platform-specific
    // string.
    if !path.exists() {
        return Err(enoent(&owned));
    }
    let root = path.to_path_buf();
    let (events_tx, events_rx) = tokio_mpsc::unbounded_channel();
    let (commands, command_rx) = channel::<Command>();
    let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel::<Result<(), Value>>(1);
    let handler_root = root.clone();
    let handler_tx = events_tx.clone();
    let handler_path = owned.clone();
    let fail_path = owned.clone();
    std::thread::Builder::new()
        .name("pi-fs-watch".to_string())
        .spawn(move || {
            // The handler is its own closure, so it needs its own copy of
            // the path: two closures inside one thread body both name it.
            let notify_path = handler_path.clone();
            let handler = move |result: notify::Result<notify::Event>| match result {
                Ok(event) => {
                    for change in translate(&event, &handler_root, recursive) {
                        let _ = handler_tx.send(change);
                    }
                }
                Err(error) => {
                    let _ =
                        handler_tx.send(WatchEvent::Failed(notify_failure(&error, &notify_path)));
                }
            };
            let mut watcher = match notify::recommended_watcher(handler) {
                Ok(watcher) => watcher,
                Err(error) => {
                    let _ = ack_tx.send(Err(notify_failure(&error, &handler_path)));
                    return;
                }
            };
            let mode = if recursive {
                RecursiveMode::Recursive
            } else {
                RecursiveMode::NonRecursive
            };
            if let Err(error) = watcher.watch(&root, mode) {
                let _ = ack_tx.send(Err(notify_failure(&error, &handler_path)));
                return;
            }
            let _ = ack_tx.send(Ok(()));
            // The watcher has to stay alive for the kernel stream to stay
            // open, and this thread is what owns it. It parks until JS
            // closes the watch; dropping out of the loop drops it.
            while let Ok(command) = command_rx.recv() {
                if matches!(command, Command::Close) {
                    break;
                }
            }
        })
        .map_err(|error| {
            failure(
                "EAGAIN",
                format!("EAGAIN: {error}, watch '{fail_path}'"),
                "watch",
                &fail_path,
            )
        })?;
    match ack_rx.recv() {
        Ok(Ok(())) => {}
        Ok(Err(failure)) => return Err(failure),
        Err(_) => {
            return Err(failure(
                "EIO",
                format!("EIO: the watcher thread stopped before it started, watch '{owned}'"),
                "watch",
                &owned,
            ))
        }
    }
    Ok(Watch {
        commands,
        events: TokioMutex::new(events_rx),
        events_tx,
    })
}

/// A live `fs.watch` event, as JSON.
///
/// A handle the store no longer has answers `{kind:"none"}`, which is
/// exactly what the pump loop reads as "stop" — the released case.
pub(crate) async fn watch_next(store: &WatchStore, handle: u64) -> Result<Value, Value> {
    let Some(watch) = store.get(handle) else {
        return Ok(json!({ "kind": "none" }));
    };
    let mut events = watch.events.lock().await;
    match events.recv().await {
        Some(event) => Ok(event.to_json()),
        None => Ok(json!({ "kind": "none" })),
    }
}

/// Run one of the `fs.watch` *handle* ops.
///
/// The open arm is not here: it needs [`crate::host::node_arg_path`] to
/// decode a `file://` URL the way every other `fs.*` op does, so
/// `host::fs_watch_call` runs it before it gets here.
pub(crate) fn watch_call(op: &str, args: &Value, store: &WatchStore) -> Result<Value, Value> {
    match op {
        "fs.watch.close" | "fs.watch.release" => {
            if let Some(handle) = args.get("handle").and_then(Value::as_u64) {
                if let Some(watch) = store.remove(handle) {
                    watch.close();
                }
            }
            Ok(json!({}))
        }
        _ => Err(failure(
            "EINVAL",
            format!("unknown fs.watch op `{op}`"),
            "watch",
            "",
        )),
    }
}

/// A `notify::Event` → the `(eventType, filename)` pairs node would emit.
fn translate(event: &notify::Event, root: &Path, recursive: bool) -> Vec<WatchEvent> {
    let Some(event_type) = event_type(&event.kind) else {
        return Vec::new();
    };
    event
        .paths
        .iter()
        .filter_map(|path| {
            filename(path, root, recursive).map(|name| WatchEvent::Change {
                event_type,
                filename: Some(name),
            })
        })
        .collect()
}

/// Node's two event types, or `None` for an event node never reports.
fn event_type(kind: &EventKind) -> Option<&'static str> {
    match kind {
        // Node never reports reads: opening or closing a file handle is
        // not a change to what the watched entry *is*.
        EventKind::Access(_) => None,
        EventKind::Create(_) | EventKind::Remove(_) => Some("rename"),
        EventKind::Modify(ModifyKind::Name(_)) => Some("rename"),
        EventKind::Modify(_) => Some("change"),
        EventKind::Any | EventKind::Other => Some("change"),
    }
}

/// The name node reports for a changed path.
fn filename(path: &Path, root: &Path, recursive: bool) -> Option<OsString> {
    if recursive {
        return match path.strip_prefix(root) {
            Ok(relative) if !relative.as_os_str().is_empty() => {
                Some(relative.as_os_str().to_os_string())
            }
            // The watched directory itself, which FSEvents reports when
            // its own entry changes.
            _ => path.file_name().map(|name| name.to_os_string()),
        };
    }
    // Non-recursive: node reports the watched entry itself and its
    // immediate children, each by base name. A deeper path can reach this
    // point because a platform backend (FSEvents, notably) watches a
    // whole tree and filters afterwards; node's contract is the filter.
    if path != root && path.parent() != Some(root) {
        return None;
    }
    path.file_name().map(|name| name.to_os_string())
}

/// The JSON envelope the prelude turns back into a node `Error`.
fn failure(code: &str, message: impl Into<String>, syscall: &str, path: &str) -> Value {
    json!({
        "kind": "error",
        "code": code,
        "message": message.into(),
        "syscall": syscall,
        "path": path,
    })
}

fn enoent(path: &str) -> Value {
    failure(
        "ENOENT",
        format!("ENOENT: no such file or directory, watch '{path}'"),
        "watch",
        path,
    )
}

fn notify_failure(error: &notify::Error, path: &str) -> Value {
    match &error.kind {
        notify::ErrorKind::PathNotFound => enoent(path),
        notify::ErrorKind::Io(io) => {
            let code = crate::host::errno_code(io);
            failure(
                &code,
                format!("{code}: {io}, watch '{path}'"),
                "watch",
                path,
            )
        }
        notify::ErrorKind::WatchNotFound => failure(
            "ENOENT",
            format!("ENOENT: no such file or directory, watch '{path}'"),
            "watch",
            path,
        ),
        notify::ErrorKind::MaxFilesWatch => failure(
            "ENOSPC",
            format!("ENOSPC: System limit for number of file watchers reached, watch '{path}'"),
            "watch",
            path,
        ),
        _ => failure(
            "EIO",
            format!("EIO: {error}, watch '{path}'"),
            "watch",
            path,
        ),
    }
}

#[cfg(test)]
mod tests {
    use notify::event::{AccessKind, CreateKind, DataChange, MetadataKind, RemoveKind, RenameMode};
    use std::path::{Path, PathBuf};

    use super::*;

    fn root() -> PathBuf {
        PathBuf::from("/watched")
    }

    #[test]
    fn event_types_fold_into_nodes_two() {
        // node's `change` is contents or metadata; `rename` is a name
        // appearing, vanishing or moving. Everything `notify` reports
        // narrower than that has to land on one side of the line.
        assert_eq!(
            event_type(&EventKind::Create(CreateKind::File)),
            Some("rename")
        );
        assert_eq!(
            event_type(&EventKind::Create(CreateKind::Folder)),
            Some("rename")
        );
        assert_eq!(
            event_type(&EventKind::Remove(RemoveKind::File)),
            Some("rename")
        );
        assert_eq!(
            event_type(&EventKind::Modify(ModifyKind::Name(RenameMode::From))),
            Some("rename")
        );
        assert_eq!(
            event_type(&EventKind::Modify(ModifyKind::Data(DataChange::Content))),
            Some("change")
        );
        assert_eq!(
            event_type(&EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any))),
            Some("change")
        );
        assert_eq!(
            event_type(&EventKind::Modify(ModifyKind::Any)),
            Some("change")
        );
        assert_eq!(event_type(&EventKind::Any), Some("change"));
        assert_eq!(event_type(&EventKind::Other), Some("change"));
    }

    #[test]
    fn a_read_is_not_an_event_node_can_report() {
        // node has exactly two event types, so an access event has no
        // spelling at all. Reporting it as `change` would be a fabricated
        // third answer rather than a coarser first one.
        assert_eq!(event_type(&EventKind::Access(AccessKind::Read)), None);
        assert_eq!(event_type(&EventKind::Access(AccessKind::Any)), None);
    }

    #[test]
    fn a_non_recursive_watch_reports_base_names() {
        assert_eq!(
            filename(Path::new("/watched/a.txt"), &root(), false),
            Some(OsString::from("a.txt"))
        );
        // FSEvents reports the watched entry itself, and node reports it
        // under its own base name rather than dropping it.
        assert_eq!(
            filename(&root(), &root(), false),
            Some(OsString::from("watched"))
        );
        // A platform backend that watches a whole tree and filters
        // afterwards still gets the node contract: a non-recursive watch
        // does not report grandchildren.
        assert_eq!(
            filename(Path::new("/watched/sub/b.txt"), &root(), false),
            None
        );
    }

    #[test]
    fn a_recursive_watch_reports_the_path_below_the_watch() {
        assert_eq!(
            filename(Path::new("/watched/sub/b.txt"), &root(), true),
            Some(OsString::from("sub/b.txt"))
        );
        assert_eq!(
            filename(Path::new("/watched/a.txt"), &root(), true),
            Some(OsString::from("a.txt"))
        );
        assert_eq!(
            filename(&root(), &root(), true),
            Some(OsString::from("watched"))
        );
    }

    #[test]
    fn a_change_event_carries_its_name_as_base64() {
        // Base64 rather than a string, because `{ encoding: "buffer" }` has
        // to hand the listener a `Buffer` and a lossy string conversion
        // would lose a non-UTF-8 name before the encoding ever applies.
        let event = WatchEvent::Change {
            event_type: "change",
            filename: Some(OsString::from("a.txt")),
        };
        let json = event.to_json();
        assert_eq!(json["kind"], json!("change"));
        assert_eq!(json["eventType"], json!("change"));
        assert_eq!(json["filename"].as_str(), Some("YS50eHQ="));
    }

    #[test]
    fn a_missing_path_is_enoent_over_the_watched_path() {
        let failure = enoent("/watched/missing");
        assert_eq!(failure["code"], json!("ENOENT"));
        assert_eq!(failure["syscall"], json!("watch"));
        assert_eq!(failure["path"], json!("/watched/missing"));
        assert_eq!(
            failure["message"],
            json!("ENOENT: no such file or directory, watch '/watched/missing'")
        );
    }
}
