//! `node:fs`'s real file descriptors — the half of the family the member
//! axis put at the top of the gap list.
//!
//! # Why this is Rust and not JS
//!
//! A descriptor is a *resource*, and this host already has one rule for
//! resources: it lives in Rust and the prelude only holds the shape JS can
//! observe. `std::fs::File` is a kernel handle whose lifetime is the
//! process's problem, not the engine's; handing JavaScript an index into a
//! Rust-owned table is the only way `closeSync` can be made to mean
//! something. The prelude's job is narrower and stated once per export:
//! parse node's flag grammar, call these ops, and shape the `Stats`.
//!
//! # Why the table is not `std::fs` on a raw fd
//!
//! Node's fd is an OS file descriptor, and a host that handed out the
//! kernel's own numbers would let `closeSync(1)` take the host's stdout
//! with it. The table hands out a **monotonic counter** instead, starting
//! at 1, and holds the `File` itself. A number that was never issued is
//! `EBADF` — which is also what node says, so the divergence is invisible
//! to an extension and the blast radius is one `File`.
//!
//! # Path mediation
//!
//! Every open goes through [`FsConnector`], never `std::fs::OpenOptions`
//! on the caller's string. Which of the two resolvers runs is decided by
//! the flags, because they answer different questions: a read-only open
//! uses [`FsConnector::resolve`], which canonicalises the path and fails
//! `ENOENT` when it is absent, and any open that can bring a file into
//! existence uses [`FsConnector::resolve_for_create`], which is the one
//! that walks up to the nearest existing ancestor. Getting this backwards
//! would either refuse to create a file in scope or create one outside
//! it, so the rule lives here rather than at the call site.
//!
//! # Reading and writing through a descriptor
//!
//! `readSync` / `writeSync` and their callback forms live here too, and the
//! reason they were not in the first cut is worth keeping because it is a
//! fact about `rquickjs` that turned out to be **false**.
//!
//! The original note here said the writable accessor "is a new `unsafe`
//! function in `pi-extensions-ffi` and a second host import that takes the
//! buffer as a live value rather than through the JSON op table". The
//! first half was already true; the second was a guess. rquickjs 0.14's
//! `TypedArray::as_raw` is a **safe** `fn` whose documented contract is
//! "valid until the next time JavaScript runs" — so no engine binding had
//! to be invented. All `pi-extensions-ffi` does is turn one
//! `NonNull<[u8]>` into a `&mut [u8]`, and that single step is the whole
//! `unsafe` budget of the crate.
//!
//! **The ops go through the existing `host_node_call` import rather than a
//! second one.** That import already carries a live `Uint8Array` as its
//! third argument (`NodePayload`), which is the byte channel `fs.writeFile`
//! has always used. So there is one entry point, one `admit`, one
//! `op_capability`, one `check_extension_fs_ownership`, one risk charge and
//! one error envelope — instead of a parallel path that would have to grow
//! all six and could disagree with them.
//!
//! The one genuinely new thing is that the payload channel runs in **two**
//! directions. [`fills_payload`] decides which, from the op name, and it
//! sits next to [`is_descriptor_op`] with a test that keeps the two tables
//! from drifting — a read that quietly arrived as a source instead of a
//! destination would be a silent data-loss bug, not a crash.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
// `Seek` / `SeekFrom` are named at their use sites rather than here:
// they belong to the non-unix positional-I/O fallback, and importing
// them unconditionally makes the unix build warn about two names it
// never reads.
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex as ParkingMutex;
use serde_json::{json, Value};

use crate::fs_connector::FsConnector;

/// Every open descriptor this host is holding.
///
/// One owner, borrowed by the op table rather than owned by it, for the
/// reason [`crate::web_socket::SocketStore`] and
/// [`crate::fs_watch::WatchStore`] are borrowed: a table the op dispatch
/// could construct per call would hand out descriptors whose `File` dies
/// with the call.
pub(crate) struct DescriptorStore {
    next: AtomicU64,
    open: ParkingMutex<HashMap<u64, File>>,
}

impl DescriptorStore {
    pub(crate) fn new() -> Self {
        // Node's fds start at 0 in principle, but every real process has
        // 0/1/2 taken before an extension runs, and a host that started at
        // 0 would make `closeSync(0)` a plausible typo with a real target.
        // Starting at 1 costs nothing and makes 0 a number this host has
        // never issued.
        Self {
            next: AtomicU64::new(1),
            open: ParkingMutex::new(HashMap::new()),
        }
    }

    /// Close every descriptor, dropping the `File`s with the map.
    ///
    /// Called from the host's `Drop` rather than from `Drop` on the store,
    /// so the release order is explicit and reviewable: the descriptors
    /// close with the host that issued them, not whenever the last
    /// borrow of the store happens to end.
    pub(crate) fn clear(&self) {
        self.open.lock().clear();
    }
}

impl Default for DescriptorStore {
    fn default() -> Self {
        Self::new()
    }
}

/// What `open`'s flags ask for, once the prelude's string has been parsed.
///
/// Kept as a struct rather than a bitmask so the four axes node actually
/// distinguishes are named. `std::fs::OpenOptions` has exactly these, and
/// the mapping below is the whole reason this type exists: a flag grammar
/// parsed into a number would have to re-derive them at every use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OpenMode {
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create: bool,
    create_new: bool,
}

impl OpenMode {
    /// `true` when the open can bring a file into existence — which is
    /// what picks the connector's resolver.
    ///
    /// Not the same question as [`Self::mutates`], and conflating them is
    /// a bug in both directions: `"r+"` is an update open on a file that
    /// is already there, so it must resolve like a read (a create-shaped
    /// resolver would report `ENOENT` for a path that exists), while it
    /// is still a write, so it must be charged one.
    pub(crate) fn creates(self) -> bool {
        self.truncate || self.create || self.create_new || self.append
    }

    /// `true` when the open can change the file — which is what picks the
    /// capability axis.
    pub(crate) fn mutates(self) -> bool {
        self.write || self.append || self.truncate || self.create || self.create_new
    }

    fn to_options(self) -> OpenOptions {
        let mut options = OpenOptions::new();
        options
            .read(self.read)
            .write(self.write)
            .append(self.append)
            .truncate(self.truncate)
            .create(self.create)
            .create_new(self.create_new);
        options
    }
}

/// Parse node's flag grammar. Returns `None` for anything node rejects.
///
/// **A table, not a character parser.** node's documented set is fourteen
/// strings, and it is not the set a character-wise reading predicts:
/// `rs+` and `sr+` are both legal while `as+` is not, and `a+s` is
/// rejected. Those are not oversights in the grammar — they are what node
/// has always done, and an extension in the wild is written against what
/// node does rather than against what the rule looks like. So the table is
/// transcribed, and it is transcribed *here*, once, where the six axes it
/// decides can be read next to the `OpenOptions` they map onto.
///
/// `s` is node's spelling for "sync" and has meant nothing since POSIX
/// 2001; it appears in the table because node accepts it, not because it
/// does anything.
pub(crate) fn parse_flags(flags: &str) -> Option<OpenMode> {
    /// Read-only, whatever the string.
    const READ: OpenMode = OpenMode {
        read: true,
        write: false,
        append: false,
        truncate: false,
        create: false,
        create_new: false,
    };
    /// Create, truncate, write. `exclusive` adds `O_EXCL`.
    const fn write(exclusive: bool) -> OpenMode {
        OpenMode {
            read: false,
            write: true,
            append: false,
            truncate: true,
            create: true,
            create_new: exclusive,
        }
    }
    /// Create, append. `exclusive` adds `O_EXCL`.
    ///
    /// `write` is `true` because `"a"` is `O_WRONLY | O_CREAT | O_APPEND`:
    /// append fixes *where* a write lands, not whether there is one, and a
    /// descriptor that cannot write would make `appendFileSync` a no-op
    /// that reports success. The numeric spelling
    /// `O_WRONLY|O_CREAT|O_APPEND` has to agree with this row, and a test
    /// is what keeps the two from drifting.
    const fn append(exclusive: bool) -> OpenMode {
        OpenMode {
            read: false,
            write: true,
            append: true,
            truncate: false,
            create: true,
            create_new: exclusive,
        }
    }
    /// Read *and* write, built from one of the three bases.
    const fn update(base: OpenMode) -> OpenMode {
        OpenMode {
            read: true,
            write: true,
            ..base
        }
    }

    match flags {
        "r" | "rs" => Some(READ),
        "r+" | "rs+" | "sr+" => Some(update(READ)),
        "w" => Some(write(false)),
        "wx" => Some(write(true)),
        "w+" => Some(update(write(false))),
        "wx+" => Some(update(write(true))),
        "a" | "as" => Some(append(false)),
        // `as+` is legal and `a+s` is not: `s` has to sit directly after
        // the base letter. `sr+` and `rs+` are both legal for the same
        // reason, and `s+r` is not. None of that is guessable, which is
        // the whole argument for the table over a character parser.
        "as+" => Some(update(append(false))),
        "ax" => Some(append(true)),
        "a+" => Some(update(append(false))),
        "ax+" => Some(update(append(true))),
        _ => None,
    }
}

/// The `O_*` bits `node:fs`'s `constants` publishes, and the only ones
/// [`parse_flags_number`] will honour.
///
/// `O_SYNC` / `O_DSYNC` / `O_DIRECTORY` / `O_NOFOLLOW` are absent on
/// purpose. They are in `constants`, an extension can read them, and
/// silently dropping one would make a call that *looks* like it took the
/// flag do something else — so a numeric flags value carrying a bit that
/// is not here is refused rather than approximated.
///
/// The values are node's, transcribed from the `fs.constants` node
/// publishes, and the host publishes the same numbers on every platform:
/// `O_CREAT` is `0o1000` (512), `O_EXCL` is `0o4000` (2048), `O_TRUNC` is
/// `0o2000` (1024) and `O_APPEND` is `0o10` (8).
///
/// They are deliberately *not* this platform's libc numbers. Node's own
/// numbers are platform-dependent -- macOS publishes the four above, Linux
/// publishes `O_CREAT` 64, `O_EXCL` 128, `O_TRUNC` 512 and `O_APPEND` 1024
/// -- and a host that answered with the platform's numbers would give the
/// same extension code two meanings on two machines, and would refuse the
/// flags node itself hands out: `parse_flags_number` would see a bit it
/// does not know and return `None` for a call node happily accepts. The
/// recording in `tests/fixtures/fs_descriptors_node.json` carries node's
/// numbers and is replayed on Linux as well as on macOS, so the numbers
/// the host publishes have to be the recorded ones on both. They are
/// transcribed here, once, and mapped onto the platform's own `open(2)`
/// bits when the file is opened (`OpenMode` is that mapping).
// Node publishes the same numbers on Windows: `fs.constants` there reports
// `O_CREAT` 512, `O_EXCL` 2048, `O_TRUNC` 1024 and `O_APPEND` 8 as well.
// (The MSVC CRT's own `_O_*` bits are 256, 1024, 512 and 8 -- those are
// what `open(2)` wants on Windows, and `OpenMode` is what maps onto them.)
#[cfg(unix)]
pub(crate) const O_APPEND: u32 = 0o10;
#[cfg(unix)]
pub(crate) const O_CREAT: u32 = 0o1000;
#[cfg(unix)]
pub(crate) const O_TRUNC: u32 = 0o2000;
#[cfg(unix)]
pub(crate) const O_EXCL: u32 = 0o4000;
#[cfg(windows)]
pub(crate) const O_APPEND: u32 = 0o10;
#[cfg(windows)]
pub(crate) const O_CREAT: u32 = 0o1000;
#[cfg(windows)]
pub(crate) const O_TRUNC: u32 = 0o2000;
#[cfg(windows)]
pub(crate) const O_EXCL: u32 = 0o4000;
const KNOWN_O_FLAGS: u32 = 0o3 | O_APPEND | O_CREAT | O_TRUNC | O_EXCL;

/// Parse a numeric `flags` argument, the other form node accepts.
///
/// `O_RDONLY` is `0`, so `fs.openSync(p, 0)` is the numeric spelling of
/// `"r"` and goes through the same read resolver.
pub(crate) fn parse_flags_number(bits: u32) -> Option<OpenMode> {
    if bits & !KNOWN_O_FLAGS != 0 {
        return None;
    }
    let base = match bits & 0o3 {
        0 => OpenMode {
            read: true,
            write: false,
            append: false,
            truncate: false,
            create: false,
            create_new: false,
        },
        1 => OpenMode {
            read: false,
            write: true,
            append: false,
            truncate: false,
            create: false,
            create_new: false,
        },
        2 => OpenMode {
            read: true,
            write: true,
            append: false,
            truncate: false,
            create: false,
            create_new: false,
        },
        _ => return None,
    };
    Some(OpenMode {
        truncate: base.truncate || bits & O_TRUNC != 0,
        create: base.create || bits & O_CREAT != 0,
        // `O_EXCL` on its own is not an access mode; it only means
        // anything next to `O_CREAT`, and `OpenOptions::create_new`
        // already implies create.
        create_new: base.create_new || bits & O_EXCL != 0,
        append: base.append || bits & O_APPEND != 0,
        ..base
    })
}

/// Open a descriptor, returning the number the prelude hands to JS.
pub(crate) fn open(
    store: &DescriptorStore,
    fs: &FsConnector,
    path: &Path,
    mode: OpenMode,
    file_mode: u32,
) -> Result<u64, DescriptorError> {
    // The two resolvers answer different questions, so the choice is the
    // flags' and not the call site's: see the module docs.
    let resolved = if mode.creates() {
        fs.resolve_for_create(path)
    } else {
        fs.resolve(path)
    }
    .map_err(DescriptorError::Connector)?;

    #[allow(unused_mut)]
    let mut options = mode.to_options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(file_mode);
    }
    #[cfg(not(unix))]
    let _ = file_mode;

    let file = options.open(&resolved).map_err(DescriptorError::Io)?;

    // `fetch_add` rather than `load`/`store`: two extensions opening at the
    // same time must not be handed the same number, and a colliding fd
    // would let one extension close another's file.
    let fd = store.next.fetch_add(1, Ordering::Relaxed);
    store.open.lock().insert(fd, file);
    Ok(fd)
}

/// Close a descriptor. The `File` is dropped here, which is what actually
/// releases the kernel handle.
pub(crate) fn close(store: &DescriptorStore, fd: u64) -> Result<(), DescriptorError> {
    store
        .open
        .lock()
        .remove(&fd)
        .map(|_| ())
        .ok_or(DescriptorError::BadFd)
}

/// `fstat` on an open descriptor.
pub(crate) fn fstat(
    store: &DescriptorStore,
    fd: u64,
) -> Result<std::fs::Metadata, DescriptorError> {
    let mut open = store.open.lock();
    let file = open.get_mut(&fd).ok_or(DescriptorError::BadFd)?;
    file.metadata().map_err(DescriptorError::Io)
}

/// `fsync` on an open descriptor.
pub(crate) fn fsync(store: &DescriptorStore, fd: u64) -> Result<(), DescriptorError> {
    let mut open = store.open.lock();
    let file = open.get_mut(&fd).ok_or(DescriptorError::BadFd)?;
    file.sync_all().map_err(DescriptorError::Io)
}

/// `fdatasync` on an open descriptor.
///
/// `sync_data` is the honest spelling of what node's `fdatasync` asks for
/// and is available on every target `std` supports, so this needs no
/// `cfg` and no libc call — the same reason `fsync` above is not a
/// hand-rolled `fsync(2)`.
pub(crate) fn fdatasync(store: &DescriptorStore, fd: u64) -> Result<(), DescriptorError> {
    let mut open = store.open.lock();
    let file = open.get_mut(&fd).ok_or(DescriptorError::BadFd)?;
    file.sync_data().map_err(DescriptorError::Io)
}

/// `ftruncate` on an open descriptor.
pub(crate) fn ftruncate(
    store: &DescriptorStore,
    fd: u64,
    length: u64,
) -> Result<(), DescriptorError> {
    let mut open = store.open.lock();
    let file = open.get_mut(&fd).ok_or(DescriptorError::BadFd)?;
    file.set_len(length).map_err(DescriptorError::Io)
}

/// `fchmod` on an open descriptor — `FileHandle.chmod`.
///
/// `set_permissions` on the open `File` rather than on the path, which is
/// the whole point of the `f` prefix and is observable: a caller that
/// replaces the file between the open and the `chmod` changes the path's
/// mode and not the handle's, and an implementation that went through the
/// path would change the other one.
///
/// The `0o7777` mask is the same one `open`'s `mode` argument gets, and for
/// the same reason: `std` honours setuid / setgid / sticky bits and no
/// extension in the corpus asks for them, so an unmasked `chmod(0o7777)`
/// would set privileges the caller did not have to ask for.
#[cfg(unix)]
pub(crate) fn fchmod(store: &DescriptorStore, fd: u64, mode: u32) -> Result<(), DescriptorError> {
    use std::os::unix::fs::PermissionsExt;
    let mut open = store.open.lock();
    let file = open.get_mut(&fd).ok_or(DescriptorError::BadFd)?;
    file.set_permissions(std::fs::Permissions::from_mode(mode & 0o7777))
        .map_err(DescriptorError::Io)
}

/// `fchmod` off unix, where the permission bits `std` can express are only
/// the read-only flag. Refused rather than approximated: a `chmod` that
/// silently answered `0644` for a request node would have applied in full
/// is a divergence nobody would find.
#[cfg(not(unix))]
pub(crate) fn fchmod(store: &DescriptorStore, fd: u64, _mode: u32) -> Result<(), DescriptorError> {
    let mut open = store.open.lock();
    let _file = open.get_mut(&fd).ok_or(DescriptorError::BadFd)?;
    Err(DescriptorError::Io(std::io::Error::from(
        std::io::ErrorKind::Unsupported,
    )))
}

/// `futimes` on an open descriptor — `FileHandle.utimes`.
///
/// The timestamps are the caller's own seconds-since-epoch numbers, exactly
/// as `fs.utimesSync` receives them, so the conversion is
/// [`crate::host::unix_seconds`] and not a second one: two
/// `f64`-to-`FileTime` conversions in one crate is two places for a
/// rounding rule to differ in.
///
/// `None` for either timestamp is *not* how node spells "leave this one
/// alone" — `FileHandle.utimes` takes two values and `stat` reports both,
/// so there is no half-specified form to honour here.
pub(crate) fn futimes(
    store: &DescriptorStore,
    fd: u64,
    atime: f64,
    mtime: f64,
) -> Result<(), DescriptorError> {
    let mut open = store.open.lock();
    let file = open.get_mut(&fd).ok_or(DescriptorError::BadFd)?;
    filetime::set_file_handle_times(
        file,
        Some(crate::host::unix_seconds(atime)),
        Some(crate::host::unix_seconds(mtime)),
    )
    .map_err(DescriptorError::Io)
}

/// `fchown` on an open descriptor — `FileHandle.chown`.
///
/// `nix::unistd::fchown` rather than `libc::fchown`, for the reason the
/// rest of this crate's syscall work is: `libc` needs an `unsafe` block and
/// this crate is `#![forbid(unsafe_code)]`. `AsRawFd` is a *safe* trait, so
/// handing nix the number costs no `unsafe` on this side — the obligation
/// nix's signature carries is the one it discharges.
///
/// `None` for either half is node's "leave it alone", and it is the only
/// way a non-root caller can call this at all: a `chown` to a different
/// owner needs privilege, and a `chown` to the *same* owner does not.
#[cfg(unix)]
pub(crate) fn fchown(
    store: &DescriptorStore,
    fd: u64,
    uid: Option<u32>,
    gid: Option<u32>,
) -> Result<(), DescriptorError> {
    use std::os::fd::AsRawFd;
    let mut open = store.open.lock();
    let file = open.get_mut(&fd).ok_or(DescriptorError::BadFd)?;
    let owner = uid.map(nix::unistd::Uid::from_raw);
    let group = gid.map(nix::unistd::Gid::from_raw);
    // `Errno` into `io::Error` rather than a `to_string`: nix's own
    // `From` is `from_raw_os_error`, so the number survives and
    // `errno_code` can still name the failure the way node names it. A
    // string here would flatten every refusal to `EIO`.
    nix::unistd::fchown(file.as_raw_fd(), owner, group)
        .map_err(|errno| DescriptorError::Io(errno.into()))
}

/// `fchown` off unix, where the syscall does not exist.
#[cfg(not(unix))]
pub(crate) fn fchown(
    store: &DescriptorStore,
    fd: u64,
    _uid: Option<u32>,
    _gid: Option<u32>,
) -> Result<(), DescriptorError> {
    let mut open = store.open.lock();
    let _file = open.get_mut(&fd).ok_or(DescriptorError::BadFd)?;
    Err(DescriptorError::Io(std::io::Error::from(
        std::io::ErrorKind::Unsupported,
    )))
}

/// Read into the caller's buffer through an open descriptor.
///
/// `position` is [`None`] for node's "use the file's own cursor" form,
/// which is what `null` and `-1` both mean; a number seeks first, so a
/// positioned read does **not** move the cursor. That asymmetry is node's
/// and it is observable (`readSync(fd, b, 0, 3, 0)` twice reads the same
/// three bytes), so it is reproduced rather than smoothed over.
///
/// One `read` and no loop, because node does not loop either. The corpus's
/// chunked-read idiom is `written += readSync(...)` on the JavaScript
/// side, and a partial read is a fact the caller has to see.
pub(crate) fn read_into(
    store: &DescriptorStore,
    fd: u64,
    storage: &mut [u8],
    offset: u64,
    length: u64,
    position: Option<u64>,
) -> Result<usize, DescriptorError> {
    let window = storage_window(storage.len(), offset, length)?;
    let mut open = store.open.lock();
    let file = open.get_mut(&fd).ok_or(DescriptorError::BadFd)?;
    match position {
        // Absent, `null` and `-1` all mean "the file's own cursor", and
        // `File::read` is exactly node's `read(2)`: it advances the offset
        // by the number of bytes it moved.
        None => file.read(&mut storage[window]).map_err(DescriptorError::Io),
        Some(position) => read_at(file, &mut storage[window], position),
    }
}

/// A positioned read, which is `pread(2)` and **not** `lseek` + `read`.
///
/// The difference is observable and this gate caught it: `seek` to 0 and
/// read five bytes leaves the file offset at 5, so a following
/// `position: null` read starts at 5. Node's positioned read does not move
/// the offset at all, so that following read starts at 0. `std::fs::File`
/// has no positional read of its own — `FileExt` is the one that maps onto
/// `pread(2)`, and it is the reason this is not written as a `seek`.
///
/// `&File` rather than `&mut File` because `pread` needs no exclusive
/// handle; that is also why this cannot share its signature with the
/// non-unix fallback below, which has to seek and therefore does.
#[cfg(unix)]
fn read_at(file: &File, storage: &mut [u8], position: u64) -> Result<usize, DescriptorError> {
    use std::os::unix::fs::FileExt as _;
    file.read_at(storage, position).map_err(DescriptorError::Io)
}

/// The Windows half, which `std` cannot express positionally.
///
/// `std::os::windows::fs::FileExt` has no `read_at`, and reaching
/// `ReadFile`/`OVERLAPPED` for it would mean an `unsafe` block this crate
/// forbids. Seek-then-read is the closest available answer and it differs
/// from node in exactly the way the module docs describe. Recorded as a
/// platform divergence rather than hidden: the corpus and this host's own
/// CI are unix.
#[cfg(not(unix))]
fn read_at(file: &mut File, storage: &mut [u8], position: u64) -> Result<usize, DescriptorError> {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(position))
        .map_err(DescriptorError::Io)?;
    file.read(storage).map_err(DescriptorError::Io)
}

/// Write the caller's bytes out through an open descriptor.
///
/// The mirror of [`read_into`], and the reason it is a separate function
/// rather than a flag is the payload direction: this one takes a shared
/// slice, because nothing in the engine's storage is being written *into*.
pub(crate) fn write_from(
    store: &DescriptorStore,
    fd: u64,
    source: &[u8],
    offset: u64,
    length: u64,
    position: Option<u64>,
) -> Result<usize, DescriptorError> {
    let window = storage_window(source.len(), offset, length)?;
    let mut open = store.open.lock();
    let file = open.get_mut(&fd).ok_or(DescriptorError::BadFd)?;
    match position {
        None => file.write(&source[window]).map_err(DescriptorError::Io),
        // `pwrite(2)` for the same reason as `read_at` above: a positioned
        // write must not move the file offset, or a following
        // `position: null` write would land somewhere the caller never
        // asked for.
        Some(position) => write_at(file, &source[window], position),
    }
}

/// A positioned write — `pwrite(2)`, and the mirror of [`read_at`].
#[cfg(unix)]
fn write_at(file: &File, source: &[u8], position: u64) -> Result<usize, DescriptorError> {
    use std::os::unix::fs::FileExt as _;
    file.write_at(source, position).map_err(DescriptorError::Io)
}

/// The Windows half, for the reason [`read_at`] gives.
#[cfg(not(unix))]
fn write_at(file: &mut File, source: &[u8], position: u64) -> Result<usize, DescriptorError> {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(position))
        .map_err(DescriptorError::Io)?;
    file.write(source).map_err(DescriptorError::Io)
}

/// The `[offset, offset + length)` window an op may touch.
///
/// Node's rule is not "the window must fit" — it is "a **non-empty**
/// window must fit", measured on v24.16.0: `readSync(fd, b, 9, 0, 0)` on a
/// five-byte buffer returns `0` and throws nothing, while `len 1` at the
/// same offset throws `must be <= -4`. The asymmetry is why this returns a
/// range instead of a length, and why the bound is computed in `i64`:
/// node's own message prints `buffer.length - offset`, which is negative
/// in exactly the case that throws.
fn storage_window(
    capacity: usize,
    offset: u64,
    length: u64,
) -> Result<std::ops::Range<usize>, DescriptorError> {
    let available = capacity as i64 - offset as i64;
    if length > 0 && length as i64 > available {
        return Err(DescriptorError::Window { available, length });
    }
    // Past-the-end with `length == 0` is legal per the rule above, so the
    // start is clamped rather than rejected; the range that falls out is
    // empty either way, which is what node returns.
    let start = usize::try_from(offset.min(capacity as u64)).unwrap_or(capacity);
    let end = start
        .saturating_add(usize::try_from(length).unwrap_or(usize::MAX))
        .min(capacity);
    Ok(start..end)
}

/// `true` for the ops this table owns.
///
/// A predicate rather than a `match` arm in `host.rs` so the two lists
/// cannot drift: `op_capability` gates these names, the dispatch routes
/// them here, and this is the one place both are written down.
pub(crate) fn is_descriptor_op(op: &str) -> bool {
    matches!(
        op,
        "fs.open"
            | "fs.close"
            | "fs.fstat"
            | "fs.fsync"
            | "fs.fdatasync"
            | "fs.ftruncate"
            | "fs.fchmod"
            | "fs.futimes"
            | "fs.fchown"
            | "fs.read"
            | "fs.readSync"
            | "fs.write"
            | "fs.writeSync"
    )
}

/// `true` for the ops that write *into* the caller's buffer.
///
/// The payload channel is bidirectional, and the direction is a property
/// of the op rather than of the call site — `fs.readSync` fills the
/// `Buffer` it is handed, everything else in the family reads the bytes it
/// is handed. Deciding it from the op name is what keeps the host's import
/// closure from having to know which of the four ops it is bridging.
///
/// Deliberately *not* a `!fills_payload` over the family: the ops that
/// take no bytes at all (`fs.open`, `fs.close`, `fs.fstat`) are neither,
/// and a predicate that answered "true" for them would ask the import
/// closure for a writable view of a buffer nobody sent. The
/// `descriptor_ops_keep_their_two_payload_tables_aligned` test is what
/// stops this table and [`is_descriptor_op`] from drifting apart.
pub(crate) fn fills_payload(op: &str) -> bool {
    matches!(op, "fs.read" | "fs.readSync")
}

/// Why a descriptor op failed.
///
/// A Rust type rather than a rendered envelope, because the rendering is
/// [`crate::host`]'s job for every other `fs.*` op: the node error carries
/// `code` / `syscall` / `path`, and a second renderer here would be a
/// second spelling of the same error that could drift from the one
/// `fs.readFile` produces.
#[derive(Debug)]
pub(crate) enum DescriptorError {
    /// The connector refused the path.
    Connector(crate::fs_connector::FsConnectorError),
    /// The kernel refused the call.
    Io(std::io::Error),
    /// A number this host never issued, or one already closed.
    BadFd,
    /// A flag string node does not accept, or an op name this table does
    /// not implement. Both are reported as `EBADF` / `EINVAL` by the
    /// caller because there is no third thing they can be.
    InvalidFlags(String),
    /// A `length` that is not a non-negative integer.
    InvalidLength,
    /// A `utimes` that did not carry both timestamps.
    ///
    /// `FileHandle.utimes(atime, mtime)` takes two values with no
    /// "leave this one alone" spelling, so a missing one is a caller
    /// mistake rather than a request the host could interpret. Node's own
    /// refusal here is a `TypeError` naming the argument.
    InvalidTimestamps,
    /// A non-empty `[offset, offset + length)` window that runs past the
    /// end of the caller's buffer.
    ///
    /// `available` is `buffer.length - offset` and is **negative** in
    /// exactly the case node throws for, because node prints that number
    /// in the message (`It must be <= -4`). Carrying it rather than
    /// recomputing it is what keeps the two renderers agreeing.
    Window { available: i64, length: u64 },
    /// The op needed bytes in the other direction than it was given, or
    /// needed bytes and got none.
    ///
    /// A shim bug rather than an extension's, so it is reported as the
    /// `ERR_INVALID_ARG_TYPE` node raises for a missing payload — the
    /// same reasoning [`node_arg_fd`] follows for a malformed `fd`.
    Payload(String),
}

/// Dispatch one descriptor op. The prelude owns the grammar; this owns the
/// handles.
pub(crate) fn descriptor_call(
    op: &str,
    args: &Value,
    store: &DescriptorStore,
    fs: &FsConnector,
    path: &Path,
    payload: &mut DescriptorPayload<'_>,
) -> Result<Value, DescriptorError> {
    match op {
        "fs.open" => {
            let mode = parse_opening_flags(args)
                .ok_or_else(|| DescriptorError::InvalidFlags(render_flags(args)))?;
            // Node's default is 0o666 before the process umask, and
            // `openSync` only differs from that when the caller says so.
            // The mask keeps a `mode` of `0o7777` from smuggling in setuid
            // and setgid bits, which `std` honours and no extension in the
            // corpus asks for.
            let file_mode = args
                .get("mode")
                .and_then(Value::as_u64)
                .map(|value| (value & 0o7777) as u32)
                .unwrap_or(0o666);
            Ok(json!(open(store, fs, path, mode, file_mode)?))
        }
        "fs.close" => close(store, node_arg_fd(args, "fd")?).map(|_| Value::Null),
        "fs.fstat" => Ok(crate::host::stat_json(&fstat(
            store,
            node_arg_fd(args, "fd")?,
        )?)),
        "fs.fsync" => fsync(store, node_arg_fd(args, "fd")?).map(|_| Value::Null),
        "fs.fdatasync" => fdatasync(store, node_arg_fd(args, "fd")?).map(|_| Value::Null),
        "fs.ftruncate" => {
            let length = args
                .get("length")
                .and_then(Value::as_u64)
                .ok_or(DescriptorError::InvalidLength)?;
            ftruncate(store, node_arg_fd(args, "fd")?, length).map(|_| Value::Null)
        }
        // The three `FileHandle` metadata writers. All three take the mode
        // / timestamps as the *JavaScript* side normalised them, because the
        // argument grammar is node's and lives in the fragment: a `chmod`
        // that took a string `"0o600"` and a `utimes` that took a `Date`
        // would each be a second implementation of a rule the probe
        // records.
        "fs.fchmod" => {
            let mode = args
                .get("mode")
                .and_then(Value::as_u64)
                .ok_or(DescriptorError::InvalidFlags(render_mode(args)))?;
            let mode = u32::try_from(mode)
                .map_err(|_| DescriptorError::InvalidFlags(render_mode(args)))?;
            fchmod(store, node_arg_fd(args, "fd")?, mode).map(|_| Value::Null)
        }
        "fs.futimes" => {
            let atime = args.get("atime").and_then(Value::as_f64);
            let mtime = args.get("mtime").and_then(Value::as_f64);
            let (Some(atime), Some(mtime)) = (atime, mtime) else {
                return Err(DescriptorError::InvalidTimestamps);
            };
            futimes(store, node_arg_fd(args, "fd")?, atime, mtime).map(|_| Value::Null)
        }
        "fs.fchown" => {
            let uid = args.get("uid").and_then(Value::as_u64);
            let gid = args.get("gid").and_then(Value::as_u64);
            let to_id =
                |value: Option<u64>| value.map(|raw| u32::try_from(raw).unwrap_or(u32::MAX));
            fchown(store, node_arg_fd(args, "fd")?, to_id(uid), to_id(gid)).map(|_| Value::Null)
        }
        "fs.read" | "fs.readSync" => {
            let (offset, length, position) = read_window_args(args)?;
            let storage = payload.take_storage(op)?;
            Ok(json!(read_into(
                store,
                node_arg_fd(args, "fd")?,
                storage,
                offset,
                length,
                position,
            )?))
        }
        "fs.write" | "fs.writeSync" => {
            let (offset, length, position) = read_window_args(args)?;
            let source = payload.source(op)?;
            Ok(json!(write_from(
                store,
                node_arg_fd(args, "fd")?,
                source,
                offset,
                length,
                position,
            )?))
        }
        _ => Err(DescriptorError::InvalidFlags(op.into())),
    }
}

/// The `(offset, length, position)` triple every read and write shares.
///
/// `position` is [`None`] for node's two "use the cursor" spellings — an
/// absent argument, `null`, and `-1` are all the same request, and the
/// prelude normalises them to one so this stays a three-field read rather
/// than a re-derivation of node's argument grammar.
type Window = (u64, u64, Option<u64>);

/// Read the window arguments, applying node's per-argument rules.
///
/// The prelude has already judged the *types* (it is the side that can
/// render `Received type string ('x')`), so what arrives here is
/// arithmetic. Two of node's rules are not "reject" rules and are
/// therefore easy to lose in a rewrite:
///
/// * a **fractional `length` truncates** — `readSync(fd, b, 0, 2.5, 0)`
///   reads 2 bytes and returns 2, it does not throw;
/// * a **fractional `offset` throws**, and so does a negative `position`
///   that is not `-1`.
///
/// `as_f64` then `trunc` is what reproduces the first; the prelude's
/// `Number.isInteger` check on `offset` and `position` is what enforces
/// the second before it gets here.
fn read_window_args(args: &Value) -> Result<Window, DescriptorError> {
    let offset = args
        .get("offset")
        .and_then(Value::as_f64)
        .map(|value| value.trunc())
        .unwrap_or(0.0);
    // The prelude always sends an explicit `length`, so the absent case is
    // a backstop rather than a path: zero is the only value that cannot
    // read past what the prelude meant, and a window that does not fit
    // then fails the same check every other out-of-range call does.
    let length = args
        .get("length")
        .and_then(Value::as_f64)
        .map(|value| value.trunc())
        .unwrap_or(0.0);
    // `position` absent, `null` and `-1` all mean "the file's own cursor",
    // and the prelude has already collapsed them to an absent key, so
    // this is `None` for exactly that one request.
    let position = args
        .get("position")
        .and_then(Value::as_f64)
        .map(|value| value.trunc().max(0.0) as u64);
    Ok((offset.max(0.0) as u64, length.max(0.0) as u64, position))
}

/// The bytes a descriptor op was handed, in the direction that op needs.
///
/// The payload channel is bidirectional and the direction is fixed by the
/// op ([`fills_payload`]), so this is an enum rather than two `Option`s:
/// two `Option`s would typecheck a state where the same buffer is both the
/// source and the destination, which is the one mistake this type exists
/// to make unrepresentable.
///
/// [`Self::take_storage`] consumes the destination, because handing out
/// `&mut` twice is exactly what must not be possible. [`Self::source`]
/// only borrows.
pub(crate) enum DescriptorPayload<'a> {
    /// The op takes no bytes (`fs.open`, `fs.close`, `fs.fstat`, ...).
    None,
    /// The op reads the caller's bytes.
    Source(&'a [u8]),
    /// The op writes into the caller's buffer.
    Storage(&'a mut [u8]),
}

impl<'a> DescriptorPayload<'a> {
    /// The writable side, for the ops [`fills_payload`] names.
    pub(crate) fn take_storage(&mut self, op: &str) -> Result<&'a mut [u8], DescriptorError> {
        match std::mem::replace(self, Self::None) {
            Self::Storage(bytes) => Ok(bytes),
            _ => Err(DescriptorError::Payload(op.into())),
        }
    }

    /// The readable side, for every other byte-taking op.
    pub(crate) fn source(&self, op: &str) -> Result<&'a [u8], DescriptorError> {
        match self {
            Self::Source(bytes) => Ok(bytes),
            _ => Err(DescriptorError::Payload(op.into())),
        }
    }
}

/// The `flags` argument in either of node's two forms.
///
/// `pub(crate)` because `op_capability` asks the same question to decide
/// which axis to charge: one grammar, parsed once, so the gate and the
/// open can never disagree about whether `"w+"` writes.
pub(crate) fn parse_opening_flags(args: &Value) -> Option<OpenMode> {
    match args.get("flags") {
        None => Some(parse_flags("r")?),
        Some(Value::String(flags)) => parse_flags(flags),
        // A flags value wider than the `O_*` set cannot be one of node's
        // own constants, so it is refused here rather than wrapped.
        Some(Value::Number(number)) => number
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .and_then(parse_flags_number),
        // `null` is `0` on node, not "use the default": node reaches its
        // numeric path, `0` is `O_RDONLY`, and `openSync(p, null)` on a
        // missing file is `ENOENT` while on an existing one it succeeds.
        // Treating it as `'r'` gives the same answer for the missing case
        // and a different one for the other, so the coercion is written
        // down rather than left to coincidence.
        Some(Value::Null) => parse_flags_number(0),
        // A boolean or an object is not a flags value on node either:
        // both are `ERR_INVALID_ARG_VALUE`.
        Some(_) => None,
    }
}

/// The flags argument as text, for the error message node writes.
/// The `mode` a `FileHandle.chmod` refusal quotes back.
///
/// The same `flags` rendering, pointed at the other argument, so a caller
/// that passed a string where node wants a number is told which argument
/// was wrong rather than being handed the `flags` list.
fn render_mode(args: &Value) -> String {
    match args.get("mode") {
        None => "undefined".to_string(),
        Some(value) => value.to_string(),
    }
}

fn render_flags(args: &Value) -> String {
    match args.get("flags") {
        None => "undefined".to_string(),
        Some(Value::String(flags)) => flags.clone(),
        Some(other) => other.to_string(),
    }
}

/// A descriptor number as the op table receives it.
///
/// A float, a string or a missing value is a *shim* bug rather than an
/// extension's, and `EBADF` is what node says for both — so the two cases
/// are deliberately not distinguished. Inventing a distinct error for the
/// second would be a claim about a contract the wire format does not make.
fn node_arg_fd(args: &Value, key: &str) -> Result<u64, DescriptorError> {
    args.get(key)
        .and_then(Value::as_u64)
        .ok_or(DescriptorError::BadFd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_cover_nodes_documented_set() {
        for (flags, expected) in [
            (
                "r",
                OpenMode {
                    read: true,
                    write: false,
                    append: false,
                    truncate: false,
                    create: false,
                    create_new: false,
                },
            ),
            ("rs", parse_flags("r").unwrap()),
            (
                "r+",
                OpenMode {
                    read: true,
                    write: true,
                    append: false,
                    truncate: false,
                    create: false,
                    create_new: false,
                },
            ),
            ("rs+", parse_flags("r+").unwrap()),
            ("sr+", parse_flags("r+").unwrap()),
            (
                "w",
                OpenMode {
                    read: false,
                    write: true,
                    append: false,
                    truncate: true,
                    create: true,
                    create_new: false,
                },
            ),
            (
                "wx",
                OpenMode {
                    read: false,
                    write: true,
                    append: false,
                    truncate: true,
                    create: true,
                    create_new: true,
                },
            ),
            (
                "w+",
                OpenMode {
                    read: true,
                    write: true,
                    append: false,
                    truncate: true,
                    create: true,
                    create_new: false,
                },
            ),
            (
                "a",
                OpenMode {
                    read: false,
                    write: true,
                    append: true,
                    truncate: false,
                    create: true,
                    create_new: false,
                },
            ),
            (
                "ax",
                OpenMode {
                    read: false,
                    write: true,
                    append: true,
                    truncate: false,
                    create: true,
                    create_new: true,
                },
            ),
            // `a+` is `O_APPEND | O_CREAT | O_RDWR`, and `O_RDWR` is
            // what makes it writable: the append is the *position* every
            // write starts from, not a bar on writing.
            (
                "a+",
                OpenMode {
                    read: true,
                    write: true,
                    append: true,
                    truncate: false,
                    create: true,
                    create_new: false,
                },
            ),
            ("as", parse_flags("a").unwrap()),
        ] {
            assert_eq!(parse_flags(flags), Some(expected), "flags {flags}");
        }
    }

    #[test]
    fn exclusive_write_plus_keeps_read() {
        // `wx+` is read *and* write *and* exclusive; dropping the read axis
        // here would make `readSync` on a `wx+` descriptor fail on a real
        // file, which is the bug this test exists to prevent.
        let mode = parse_flags("wx+").unwrap();
        assert!(mode.read && mode.write && mode.create_new && !mode.append);
        assert!(mode.mutates());
    }

    #[test]
    fn creates_and_mutates_answer_different_questions() {
        // `creates()` picks the connector resolver; `mutates()` picks the
        // capability axis. `"r+"` is the case that separates them: it
        // resolves like a read, because the file is already there, and is
        // charged like a write, because it can change what is in it.
        let update = parse_flags("r+").unwrap();
        assert!(!update.creates(), "r+ must not use the create resolver");
        assert!(update.mutates(), "r+ must be charged FsWrite");

        for flags in ["r", "rs", "r+", "rs+", "sr+"] {
            let mode = parse_flags(flags).unwrap();
            assert!(!mode.creates(), "flags {flags} must resolve like a read");
        }
        for flags in ["w", "wx", "w+", "wx+", "a", "ax", "a+", "ax+"] {
            let mode = parse_flags(flags).unwrap();
            assert!(mode.creates(), "flags {flags} must use the create resolver");
            assert!(mode.mutates(), "flags {flags} must be charged FsWrite");
        }
    }

    /// The lifecycle, end to end, on a real file.
    ///
    /// A unit test rather than a differential one because the properties
    /// being pinned here are the ones node cannot be asked about: that a
    /// number this host never issued is `EBADF` (node would answer
    /// `EBADF` too, but for a *kernel* fd it did issue), and that closing
    /// twice is refused rather than silently succeeding. The
    /// node-visible half is gated in `tests/fs_descriptors.rs`.
    #[test]
    fn lifecycle_refuses_a_number_this_host_never_issued() {
        let store = DescriptorStore::new();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"hello").unwrap();
        let fs = FsConnector::pass_through();

        assert!(matches!(close(&store, 9999), Err(DescriptorError::BadFd)));
        assert!(matches!(fstat(&store, 0), Err(DescriptorError::BadFd)));

        let fd = open(&store, &fs, &file, parse_flags("r").unwrap(), 0o666).unwrap();
        assert_eq!(fd, 1, "the first descriptor this host issues is 1");
        assert_eq!(fstat(&store, fd).unwrap().len(), 5);
        close(&store, fd).unwrap();
        // A second close is EBADF, not a no-op: a double close that
        // succeeded would let a stale number look live.
        assert!(matches!(close(&store, fd), Err(DescriptorError::BadFd)));

        // `fsync` and `ftruncate` run on an update descriptor because that
        // is the only kind they accept: macOS answers `EINVAL` to
        // `fsync` on a read-only fd, and node inherits that, so a test
        // that used `"r"` here would be asserting the host is *less*
        // capable than the platform.
        let fd = open(&store, &fs, &file, parse_flags("r+").unwrap(), 0o666).unwrap();
        assert_eq!(fd, 2);
        fsync(&store, fd).unwrap();
        fdatasync(&store, fd).unwrap();
        ftruncate(&store, fd, 3).unwrap();
        assert_eq!(fstat(&store, fd).unwrap().len(), 3);
        close(&store, fd).unwrap();
    }

    #[test]
    fn a_read_open_does_not_create_and_a_write_open_does() {
        let store = DescriptorStore::new();
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("new.txt");
        let fs = FsConnector::pass_through();

        // `"r"` on an absent path is the kernel's ENOENT, not the
        // connector's: the read resolver canonicalises the *parent* and
        // joins the base name, so it hands a well-formed path to
        // `open(2)` and the refusal comes back with its errno intact. The
        // assertion is that nothing was created, which is the property
        // that matters.
        assert!(matches!(
            open(&store, &fs, &missing, parse_flags("r").unwrap(), 0o666),
            Err(DescriptorError::Io(_))
        ));
        assert!(!missing.exists(), "a read open must not create the file");
        let fd = open(&store, &fs, &missing, parse_flags("w").unwrap(), 0o666).unwrap();
        assert!(missing.exists());
        close(&store, fd).unwrap();
    }

    #[test]
    fn two_opens_never_share_a_number() {
        let store = DescriptorStore::new();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        let fs = FsConnector::pass_through();
        let a = open(&store, &fs, &file, parse_flags("r").unwrap(), 0o666).unwrap();
        let b = open(&store, &fs, &file, parse_flags("r").unwrap(), 0o666).unwrap();
        assert_ne!(
            a, b,
            "a colliding number would let one close the other's file"
        );
    }

    #[test]
    fn clear_releases_every_handle() {
        let store = DescriptorStore::new();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"x").unwrap();
        let fs = FsConnector::pass_through();
        let fd = open(&store, &fs, &file, parse_flags("r").unwrap(), 0o666).unwrap();
        store.clear();
        assert!(matches!(fstat(&store, fd), Err(DescriptorError::BadFd)));
    }

    /// Every string node rejects, transcribed from `fs.openSync` on
    /// v24.16.0. The awkward ones are the point: `as+` is legal and `a+s`
    /// is not, `sr+` is legal and `s+r` is not. A character-wise reading
    /// of the grammar accepts all four wrongly, which is why
    /// [`parse_flags`] is a table.
    #[test]
    fn strings_node_rejects_are_rejected() {
        for flags in [
            "", "+", "x", "r++", "rw", "ar", "a+s", "s+r", "z", "rz", "wa", "q+", "1", "r+x",
        ] {
            assert_eq!(parse_flags(flags), None, "flags {flags:?} must be rejected");
        }
    }

    /// The numeric form, and the bits this host refuses to approximate.
    #[test]
    fn numeric_flags_cover_the_bits_node_publishes() {
        // `O_RDONLY` is 0, so the default and `0` agree.
        // The access mode is the low two bits and nothing else: `1` is
        // `O_WRONLY`, which is *not* `"w"` — `"w"` adds `O_TRUNC` and
        // `O_CREAT`, and a numeric flags value has to say so.
        assert_eq!(parse_flags_number(0), parse_flags("r"));
        assert_eq!(
            parse_flags_number(1),
            Some(OpenMode {
                read: false,
                write: true,
                append: false,
                truncate: false,
                create: false,
                create_new: false
            })
        );
        assert_eq!(parse_flags_number(2), parse_flags("r+"));
        // `O_WRONLY | O_CREAT | O_TRUNC` is `"w"`, and
        // `O_WRONLY | O_CREAT | O_APPEND` is `"a"`.
        assert_eq!(
            parse_flags_number(0o1 | O_CREAT | O_TRUNC),
            parse_flags("w")
        );
        assert_eq!(
            parse_flags_number(0o1 | O_CREAT | O_APPEND),
            parse_flags("a")
        );
        // O_APPEND | O_CREAT | O_RDWR, which is what `a+` means.
        assert_eq!(
            parse_flags_number(O_APPEND | O_CREAT | 0o2),
            parse_flags("a+")
        );
        // O_DIRECTORY (0o200000) is readable through `fs.constants` and
        // must be refused rather than quietly dropped: a caller that asked
        // for a directory fd and got a file fd is worse off than one that
        // was told no.
        assert_eq!(parse_flags_number(0o4000000), None); // O_DIRECTORY
        assert_eq!(parse_flags_number(0o200), None); // O_SYNC
        assert_eq!(parse_flags_number(u32::MAX), None);
    }

    #[test]
    fn the_three_non_string_forms_are_each_themselves() {
        let empty = serde_json::json!({});
        let zero = serde_json::json!({ "flags": 0 });
        // No argument and an explicit `O_RDONLY` are the same open.
        assert_eq!(parse_opening_flags(&empty), parse_opening_flags(&zero));
        // `null` is `0` on node — measured: `openSync(p, null)` on a
        // missing file is `ENOENT`, which is what an `O_RDONLY` open of a
        // missing file is. It is not "use the default", and treating the
        // two as the same would be indistinguishable here and wrong on an
        // existing file only if the default ever stopped being `'r'`.
        assert_eq!(
            parse_opening_flags(&serde_json::json!({ "flags": null })),
            parse_opening_flags(&zero)
        );
        // A boolean and an object are `ERR_INVALID_ARG_VALUE` on node.
        assert_eq!(
            parse_opening_flags(&serde_json::json!({ "flags": true })),
            None
        );
        assert_eq!(
            parse_opening_flags(&serde_json::json!({ "flags": {} })),
            None
        );
    }

    /// The window rule, case by case, because it is the one piece of
    /// arithmetic in this file that is **not** "reject anything that does
    /// not fit": an empty window past the end is legal and returns 0.
    #[test]
    fn the_window_rule_is_only_about_non_empty_windows() {
        // `readSync(fd, five, 9, 0, 0)` — node returns 0 and throws
        // nothing, so the range is empty rather than out of bounds.
        assert_eq!(storage_window(5, 9, 0).ok(), Some(5..5));
        // `readSync(fd, five, 9, 1, 0)` — node throws, and reports
        // `buffer.length - offset`, which is the negative number the
        // variant carries.
        assert!(matches!(
            storage_window(5, 9, 1),
            Err(DescriptorError::Window {
                available: -4,
                length: 1
            })
        ));
        // The in-range cases, including the boundary.
        assert_eq!(storage_window(5, 0, 0).ok(), Some(0..0));
        assert_eq!(storage_window(5, 0, 5).ok(), Some(0..5));
        assert_eq!(storage_window(5, 2, 3).ok(), Some(2..5));
        // An empty buffer is a legal thing to read into.
        assert_eq!(storage_window(0, 0, 0).ok(), Some(0..0));
        assert!(matches!(
            storage_window(0, 0, 1),
            Err(DescriptorError::Window {
                available: 0,
                length: 1
            })
        ));
    }

    /// The two payload tables are one decision written twice — "does this
    /// op belong to the descriptor family" and "does it write into the
    /// caller's buffer" — and a name in one but not the other is a silent
    /// data-direction bug rather than a failure. Asserting the
    /// relationship is what keeps them from drifting.
    #[test]
    fn descriptor_ops_keep_their_two_payload_tables_aligned() {
        for op in [
            "fs.open",
            "fs.close",
            "fs.fstat",
            "fs.fsync",
            "fs.fdatasync",
            "fs.ftruncate",
            "fs.fchmod",
            "fs.futimes",
            "fs.fchown",
            "fs.read",
            "fs.readSync",
            "fs.write",
            "fs.writeSync",
        ] {
            assert!(is_descriptor_op(op), "{op} is not in the descriptor family");
        }
        for op in ["fs.read", "fs.readSync"] {
            assert!(fills_payload(op), "{op} must fill the caller's buffer");
        }
        // Everything that carries bytes but does not fill one.
        for op in ["fs.write", "fs.writeSync", "fs.ftruncate", "fs.open"] {
            assert!(!fills_payload(op), "{op} must not fill the caller's buffer");
        }
        // And the four that are neither — a predicate that answered
        // "true" for these would ask the import closure for a writable
        // view of a buffer nobody sent. The three `FileHandle` metadata
        // writers are in this set for the same reason: they move no bytes
        // in either direction.
        for op in [
            "fs.open",
            "fs.close",
            "fs.fstat",
            "fs.fsync",
            "fs.fdatasync",
            "fs.fchmod",
            "fs.futimes",
            "fs.fchown",
        ] {
            assert!(is_descriptor_op(op) && !fills_payload(op), "{op}");
        }
        // A neighbouring family must not be captured by either.
        for op in [
            "fs.readFile",
            "fs.writeFile",
            "fs.watch.close",
            "webBinary.read",
        ] {
            assert!(
                !is_descriptor_op(op),
                "{op} leaked into the descriptor family"
            );
            assert!(!fills_payload(op), "{op} leaked into the filling set");
        }
    }

    /// Node's argument grammar for the window, as the prelude normalises
    /// it before the op sees it. The two rules that are easy to lose are
    /// that a **fractional length truncates** and that a missing key means
    /// zero rather than "unbounded" — the second is what stops a
    /// malformed call from reading an arbitrary number of bytes.
    #[test]
    fn window_arguments_follow_the_measured_normalisation() {
        let args = |json: Value| read_window_args(&json).unwrap();
        assert_eq!(args(json!({})), (0, 0, None));
        assert_eq!(
            args(json!({"offset": 2, "length": 3, "position": 7})),
            (2, 3, Some(7))
        );
        // 2.5 truncates rather than throwing.
        assert_eq!(args(json!({"offset": 0.0, "length": 2.5})), (0, 2, None));
        // A negative position is clamped by the prelude before it gets
        // here, and an absent one is node's "use the cursor".
        assert_eq!(args(json!({"position": null})), (0, 0, None));
        assert_eq!(args(json!({"position": 0})), (0, 0, Some(0)));
    }
}
