//! `node:fs`'s directory *handles* — the resource behind `fs.opendir`,
//! `fs.opendirSync` and `fs/promises.opendir`.
//!
//! # Why this is a table and not a `ReadDir` in JavaScript
//!
//! A `std::fs::ReadDir` is an open kernel directory stream, and it is the
//! same kind of thing [`crate::fs_descriptors`] holds a `File` for: a
//! resource whose lifetime is the process's problem, not the engine's.
//! `for await (const entry of dir)` holds one across a suspension point,
//! so "hand the extension a number and keep the stream in a table" is the
//! only arrangement in which `close()` can be made to mean something. The
//! counter starts at 1 for the reason it does there — 0/1/2 are taken in
//! any real process, and a number this host never issued is `EBADF`-shaped
//! rather than a plausible typo with a real target.
//!
//! # One entry at a time, and `None` at the end
//!
//! `Dir.read()` resolves to one `Dirent` or to `null`, and that is the whole
//! contract: node does not buffer the directory either, so a directory with
//! a million entries does not become a million `Dirent`s held in the host
//! while the extension has read the first. A caller that wants them all
//! loops, which is what the probe records as the difference between an
//! explicit `read` loop and `for await`.
//!
//! # `parentPath` is the caller's spelling, not the resolved one
//!
//! Node reports the path *as it was written*: `opendir("./sub")` yields
//! `parentPath: "./sub"` on every entry, not the absolute path the kernel
//! walked to. On macOS those are two different strings for the same
//! directory (`/var/...` against `/private/var/...`), so reading the
//! resolved path would put a spelling in the fixture that node never emits.
//! The `spelled` half of [`crate::fs_paths::NodePath`] is what carries it,
//! and it is stored beside the stream rather than recomputed per entry.
//!
//! # The `Dirent` shape is built once, here
//!
//! `readdirSync(path, { withFileTypes: true })` and `opendir(path).read()`
//! return the same class on node, and an extension that compares the two is
//! checking that they agree. They are built from one [`Dirent`] type and one
//! [`Dirent::to_json`] so they cannot drift — the alternative is two
//! hand-written JSON literals that agree until someone adds an eighth
//! predicate to one of them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex as ParkingMutex;
use serde_json::{json, Value};
use thiserror::Error;

use crate::fs_connector::{FsConnector, FsConnectorError};

/// One open directory stream plus the path node will report for it.
struct OpenDir {
    entries: std::fs::ReadDir,
    spelled: PathBuf,
}

/// Every directory handle this host is holding.
///
/// One owner, borrowed by the op table rather than owned by it, for the
/// same reason [`crate::fs_descriptors::DescriptorStore`] and
/// [`crate::fs_watch::WatchStore`] are: a table the op dispatch could build
/// per call would hand out handles whose stream dies with the call.
pub(crate) struct DirStore {
    next: AtomicU64,
    open: ParkingMutex<HashMap<u64, OpenDir>>,
}

impl DirStore {
    pub(crate) fn new() -> Self {
        Self {
            next: AtomicU64::new(1),
            open: ParkingMutex::new(HashMap::new()),
        }
    }

    /// Close every handle, dropping the streams with the map.
    ///
    /// Called from the host's `Drop` alongside
    /// [`crate::fs_descriptors::DescriptorStore::clear`], so the release
    /// order is explicit: the streams close with the host that issued them.
    pub(crate) fn clear(&self) {
        self.open.lock().clear();
    }
}

impl Default for DirStore {
    fn default() -> Self {
        Self::new()
    }
}

/// One directory entry, in the shape node's `Dirent` reports.
///
/// Three predicates and not seven, because the other four are answered from
/// these on the JavaScript side and `std` cannot report them for a stream
/// that was never `stat`ed — the same split `makeDirent` already had. The
/// type exists so the *pair* of entry points shares one definition; the
/// predicates that are always false stay in the fragment, next to the
/// `S_IFMT` table that explains them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Dirent {
    pub(crate) name: String,
    pub(crate) parent: String,
    pub(crate) is_file: bool,
    pub(crate) is_directory: bool,
    pub(crate) is_symbolic_link: bool,
}

impl Dirent {
    /// Read one entry off a stream.
    ///
    /// `DirEntry::metadata` is the call that decides `isSymbolicLink`, and
    /// it is the right one: unlike `DirEntry::path().metadata()` it does
    /// not follow the link, which is the whole difference between a
    /// symlink and the file it points at in a `readdir` listing.
    pub(crate) fn from_entry(entry: &std::fs::DirEntry, parent: &Path) -> std::io::Result<Self> {
        let meta = entry.metadata()?;
        Ok(Self {
            name: entry.file_name().to_string_lossy().into_owned(),
            parent: parent.to_string_lossy().into_owned(),
            is_file: meta.is_file(),
            is_directory: meta.is_dir(),
            is_symbolic_link: meta.file_type().is_symlink(),
        })
    }

    /// The op-channel shape.
    ///
    /// `parentPath` is an own enumerable property on node's `Dirent` and
    /// `path` is `undefined` there (it was renamed in Node 20 and the old
    /// name is gone rather than aliased), so the field is spelled the new
    /// way and the fragment publishes no `path`.
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "parentPath": self.parent,
            "isFile": self.is_file,
            "isDirectory": self.is_directory,
            "isSymbolicLink": self.is_symbolic_link,
        })
    }
}

/// A `node:fs` directory refusal.
#[derive(Debug, Error)]
pub(crate) enum DirError {
    /// The connector refused the path: out of scope, or unresolvable.
    #[error("{0}")]
    Connector(#[from] FsConnectorError),
    /// The stream itself failed — `ENOTDIR` on a file, `EACCES` on a
    /// directory the process cannot read, and a mid-walk `ENOENT` for an
    /// entry that was removed between the open and the read.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// A handle this host did not issue, or one already closed.
    ///
    /// The fragment normally catches this itself, because node's `Dir`
    /// tracks its own closed flag in JavaScript and the message node prints
    /// (`ERR_DIR_CLOSED` / `Directory handle was closed`) is the same
    /// whether the refusal came from the flag or from a stale number. This
    /// arm is what a number forged by an extension gets.
    #[error("Directory handle was closed")]
    Closed,
}

/// Open a directory, returning the number the fragment hands to JS.
///
/// `resolve` rather than `resolve_for_create`: an `opendir` can never bring
/// anything into existence, so the create-shaped resolver — which walks up
/// to the nearest existing ancestor — would turn `ENOENT` for a missing
/// directory into a scope check against its parent. A missing directory
/// therefore answers `ENOENT` from `canonicalize`, which is the code node
/// reports, rather than from a walk that never happens.
pub(crate) fn open(
    store: &DirStore,
    fs: &FsConnector,
    path: &Path,
    spelled: &Path,
) -> Result<u64, DirError> {
    // Through the connector even though the dispatch arm has already run
    // the ownership gate. The two answer different questions: the gate
    // asks "is this path inside the extension's declared root", and
    // `resolve` canonicalises — which is what turns a path that *reaches*
    // out of scope through a symlink into the same refusal `fs.readdir`
    // gives, instead of a listing the gate would have approved and the
    // filesystem would not.
    let canonical = fs.resolve(path)?;
    let entries = std::fs::read_dir(&canonical)?;
    let id = store.next.fetch_add(1, Ordering::Relaxed);
    store.open.lock().insert(
        id,
        OpenDir {
            entries,
            spelled: spelled.to_path_buf(),
        },
    );
    Ok(id)
}

/// Read the next entry, or `None` at the end of the directory.
///
/// One entry and no lookahead: node's `Dir.read` is a single `uv_fs_readdir`
/// for the same reason, and a batched read would have to either hold the
/// batch somewhere or hand back a different object than node does.
pub(crate) fn read(store: &DirStore, id: u64) -> Result<Option<Dirent>, DirError> {
    let mut open = store.open.lock();
    let handle = open.get_mut(&id).ok_or(DirError::Closed)?;
    let parent = handle.spelled.clone();
    loop {
        let Some(entry) = handle.entries.next() else {
            return Ok(None);
        };
        let entry = entry?;
        match Dirent::from_entry(&entry, &parent) {
            Ok(dirent) => return Ok(Some(dirent)),
            // An entry that vanished between the open and the read is not
            // an error node reports: `readdir` skips it and keeps going.
            // Reporting it would make a directory an extension is actively
            // cleaning out of fail a walk that node completes.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(DirError::Io(error)),
        }
    }
}

/// Close a handle, dropping the stream.
pub(crate) fn close(store: &DirStore, id: u64) -> Result<(), DirError> {
    store
        .open
        .lock()
        .remove(&id)
        .map(|_| ())
        .ok_or(DirError::Closed)
}

/// Dispatch one directory op.
pub(crate) fn dir_call(
    op: &str,
    args: &Value,
    store: &DirStore,
    fs: &FsConnector,
    path: &Path,
    spelled: &Path,
) -> Result<Value, DirError> {
    match op {
        "fs.opendir" => {
            let id = open(store, fs, path, spelled)?;
            Ok(json!({ "id": id, "path": spelled.to_string_lossy() }))
        }
        // `null`, not a missing key: the fragment's `read` is what turns
        // this into the `null` a `for await` loop terminates on, and a
        // missing key would arrive as `undefined` and never end the loop.
        "fs.dirread" => Ok(match read(store, node_arg_id(args)?)? {
            Some(entry) => entry.to_json(),
            None => Value::Null,
        }),
        "fs.dirclose" => close(store, node_arg_id(args)?).map(|_| Value::Null),
        _ => Err(DirError::Closed),
    }
}

/// `true` for the ops this table owns.
///
/// A predicate for the same reason [`crate::fs_descriptors::is_descriptor_op`]
/// is one: `op_capability` gates these names, the dispatch routes them
/// here, and this is the one place both are written down. A directory
/// handle is not a descriptor — different resource, different table, and
/// node has no operation that takes one — so the two families stay
/// disjoint rather than sharing a predicate.
pub(crate) fn is_dir_op(op: &str) -> bool {
    matches!(op, "fs.opendir" | "fs.dirread" | "fs.dirclose")
}

fn node_arg_id(args: &Value) -> Result<u64, DirError> {
    args.get("id")
        .and_then(Value::as_u64)
        .ok_or(DirError::Closed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory per call, named after a counter rather than after
    /// the test: `cargo test` runs these in parallel threads inside one
    /// process, so a directory named after the pid would be five tests
    /// deleting each other's entries.
    fn scratch(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("pi_fs_dir/{}-{tag}-{unique}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    fn store_with(tag: &str, files: &[(&str, &str)]) -> (DirStore, PathBuf) {
        let dir = scratch(tag);
        for (name, body) in files {
            std::fs::write(dir.join(name), body).expect("write");
        }
        (DirStore::new(), dir)
    }

    #[test]
    fn read_yields_every_entry_then_none() {
        let (store, dir) = store_with("read", &[("a", "1"), ("b", "2")]);
        let id = open(&store, &FsConnector::pass_through(), &dir, &dir).expect("open");
        let mut names = vec![read(&store, id).expect("read").expect("entry").name];
        names.push(read(&store, id).expect("read").expect("entry").name);
        assert!(read(&store, id).expect("read").is_none());
        // And it stays `None` — the end of a directory is not a state the
        // next call can leave.
        assert!(read(&store, id).expect("read").is_none());
        names.sort();
        assert_eq!(names, vec!["a".to_string(), "b".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_releases_the_handle_and_a_second_close_is_refused() {
        let (store, dir) = store_with("read", &[("a", "1")]);
        let id = open(&store, &FsConnector::pass_through(), &dir, &dir).expect("open");
        assert!(close(&store, id).is_ok());
        assert!(matches!(close(&store, id), Err(DirError::Closed)));
        assert!(matches!(read(&store, id), Err(DirError::Closed)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_number_this_host_never_issued_is_closed_shaped() {
        let store = DirStore::new();
        assert!(matches!(read(&store, 0), Err(DirError::Closed)));
        assert!(matches!(read(&store, 9999), Err(DirError::Closed)));
    }

    #[test]
    fn opening_a_file_is_enotdir_and_a_gap_is_enoent() {
        let (store, dir) = store_with("read", &[("a", "1")]);
        let fs = FsConnector::pass_through();
        let file = dir.join("a");
        let errno = |error: DirError| match error {
            DirError::Io(inner) => inner.raw_os_error(),
            other => panic!("expected an errno, got {other:?}"),
        };
        let error = open(&store, &fs, &file, &file).expect_err("a file is not a directory");
        assert_eq!(errno(error), Some(20), "ENOTDIR, not a generic refusal");
        let missing = dir.join("nope");
        let error = open(&store, &fs, &missing, &missing).expect_err("no such directory");
        assert_eq!(errno(error), Some(2), "ENOENT");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parent_path_is_the_callers_spelling_rather_than_the_resolved_one() {
        let (store, dir) = store_with("read", &[("a", "1")]);
        let fs = FsConnector::pass_through();
        // A spelling that is not the path the connector resolved: the
        // fragment anchored `sub` against the session cwd, and node reports
        // the entry's parent as the caller wrote it.
        let spelled = PathBuf::from("./sub");
        let id = open(&store, &fs, &dir, &spelled).expect("open");
        let entry = read(&store, id).expect("read").expect("entry");
        assert_eq!(entry.parent, "./sub");
        // The op answers the same spelling, because `dir.path` is read off
        // this and off nothing else.
        let answered =
            dir_call("fs.opendir", &json!({}), &store, &fs, &dir, &spelled).expect("opendir");
        assert_eq!(answered["path"], json!("./sub"));
        assert!(answered["id"].as_u64().expect("an id") > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_symlink_entry_is_reported_as_a_symlink() {
        let (store, dir) = store_with("read", &[("target", "1")]);
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("target"), dir.join("link")).expect("symlink");
        let fs = FsConnector::pass_through();
        let id = open(&store, &fs, &dir, &dir).expect("open");
        let mut entries: Vec<Dirent> = Vec::new();
        while let Some(entry) = read(&store, id).expect("read") {
            entries.push(entry);
        }
        let link = entries
            .iter()
            .find(|entry| entry.name == "link")
            .expect("the link is listed");
        assert!(
            link.is_symbolic_link,
            "readdir must not follow the link, or a link to a file is a file"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_dirent_json_carries_the_name_and_the_parent_path() {
        let dirent = Dirent {
            name: "a".to_string(),
            parent: "/tmp/x".to_string(),
            is_file: true,
            is_directory: false,
            is_symbolic_link: false,
        };
        let json = dirent.to_json();
        assert_eq!(json["name"], json!("a"));
        assert_eq!(json["parentPath"], json!("/tmp/x"));
        assert_eq!(json["isFile"], json!(true));
        assert_eq!(json["isDirectory"], json!(false));
        assert_eq!(json["isSymbolicLink"], json!(false));
        // `path` is not a field: node renamed it and left no alias, so an
        // entry that still answered `path` would pass a comparison node
        // fails.
        assert!(json.get("path").is_none());
    }
}
