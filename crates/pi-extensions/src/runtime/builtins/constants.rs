//! `node:constants` — the `O_*` open flags, the `errno` values, the signal
//! numbers, the `S_IF*` / `S_I*` mode bits and libuv's dirent ABI.
//!
//! Pure data, so the data is in Rust and the JavaScript only assembles the
//! object: the install script asks for one `constants.table` op and builds
//! the module from the pairs it gets back. Writing the table as a JavaScript
//! literal would have put the numbers back in a second language, where a typo
//! is invisible until an `open` fails on somebody else's platform.
//!
//! **Every platform-dependent value comes from this platform's headers, not
//! from a written-out number.** That is the whole reason the file exists in
//! this shape. An earlier revision carried the Linux values as literals, on
//! the reasoning that "this host is POSIX-only". That reasoning is wrong in a
//! way only a real run exposes: the open flags are *not* the same on every
//! POSIX. On macOS `O_APPEND` is 8 and `O_CREAT` is 512; on Linux they are
//! 1024 and 64. So `graceful-fs`, which opens its lstat through
//! `fs.openSync(path, constants.O_RDONLY | constants.O_SYMLINK)`, was handing
//! `open(2)` a flag word built from Linux numbers while `fs.constants` — the
//! same numbers, one function away — reported the macOS ones. Two answers to
//! one question inside one process, and the wrong one is the one extensions
//! reach for, because `fs.constants` is newer and `constants` is what the
//! older corpus still calls.
//!
//! The values now come from `libc`, the same source `fs_constants_json` uses
//! for `fs.constants`, so the two cannot drift apart again. What cannot come
//! from a header — libuv's `UV_DIRENT_*` / `UV_FS_*`, `os.setPriority`'s
//! levels, `copyFile`'s flags — stays a literal, because those are ABI
//! numbers rather than operating-system ones and have exactly one correct
//! value everywhere.
//!
//! **The four flags the host *interprets* are the exception, and they are
//! pinned.** `O_CREAT`, `O_EXCL`, `O_TRUNC` and `O_APPEND` are not merely
//! reported: a numeric `flags` word carrying them is *acted on*, and the
//! host has to read the same number as the same flag on every platform it
//! runs on. Their values are therefore node's published ones — `O_CREAT` is
//! 512, `O_EXCL` 2048, `O_TRUNC` 1024, `O_APPEND` 8 — transcribed once, in
//! `fs_descriptors`, and translated onto the platform's own `open(2)` bits
//! when the file is opened. The alternative is what this table used to do:
//! report the platform's numbers and *parse* the platform's numbers, which
//! means a recording taken on one platform cannot be replayed on another,
//! and an extension that composes a flag word out of `fs.constants` and
//! hands it back to the host is at the mercy of whichever platform it
//! happens to be running on. The flags the host does *not* honour stay
//! platform-derived, because nothing here interprets them and a header is
//! the honest source for them.
//!
//! **What is deliberately absent.** Node also exports the OpenSSL constants
//! (`SSL_OP_*`, `TLS1_3_VERSION`, `OPENSSL_VERSION_NUMBER`), the engine and
//! DH selectors, and the RSA padding modes. This host has no TLS stack, so
//! there is no honest value to publish: `SSL_OP_NO_TLSv1_3` would have to be
//! either a real OpenSSL number (a lie about a stack that does not exist here)
//! or a made-up one (worse). An extension that reaches for them is reaching
//! for a capability the host does not have, and it should be told so by
//! reading `undefined`, not handed a plausible-looking constant that fails
//! somewhere far away. `scripts/node_module_coverage.py` counts the gap so it
//! stays visible.
//!
//! Deprecated in Node in favour of `fs.constants`, but not removed, and the
//! corpus still needs it: `graceful-fs` (which `proper-lockfile` requires,
//! which `@llmgates_api/pi-llmgates-provider` requires) opens its lstat
//! through `fs.openSync(path, constants.O_RDONLY | constants.O_SYMLINK)`.

#[cfg(unix)]
use nix::libc as c;

/// The Windows half of the constant table.
///
/// `nix` is a unix-only crate, so on Windows the numbers come from `libc`'s
/// Windows module instead — the same CRT `errno` / `signal` / `fcntl`
/// headers Node's own `constants` module is built from, which is why the
/// `E*` family matches Node there value for value.
///
/// The families Windows has no equivalent for are written out below with
/// the POSIX numbering, and they are marked as such: Windows has no
/// process groups, no `rtld` modes, no `open` flags for symlinks and no
/// `stat` mode bits, so there is no honest Windows number to publish. The
/// POSIX number is published instead so that an extension comparing a
/// constant keeps comparing the same value it does on every other
/// platform, rather than reading a zero it cannot interpret.
#[cfg(windows)]
mod c {
    pub use libc::*;

    // `access(2)` modes. Windows' `_access` understands the existence,
    // read and write bits; it has no execute bit, so `X_OK` keeps the
    // POSIX number it has everywhere else.
    pub const F_OK: i32 = 0;
    pub const R_OK: i32 = 4;
    pub const W_OK: i32 = 2;
    pub const X_OK: i32 = 1;

    // The `open(2)` flags Windows has no name for. libuv's Windows values:
    // the no-ops are 0, and `O_SYNC` / `O_DSYNC` are the CRT's write-through
    // bits (`UV_FS_O_SYNC` / `UV_FS_O_DSYNC` in `uv/win.h`).
    pub const O_NOCTTY: i32 = 0;
    pub const O_NONBLOCK: i32 = 0;
    pub const O_NOFOLLOW: i32 = 0;
    pub const O_DIRECTORY: i32 = 0;
    pub const O_DSYNC: i32 = 0x04000000;
    pub const O_SYNC: i32 = 0x08000000;

    // The dynamic-linker modes. Windows has no `dlopen` modes to mirror;
    // POSIX numbering (the values the unix build reads from `libc`).
    pub const RTLD_LAZY: i32 = 1;
    pub const RTLD_NOW: i32 = 2;
    pub const RTLD_GLOBAL: i32 = 0x100;
    pub const RTLD_LOCAL: i32 = 0;

    // The signals Windows does not raise. The six it does have
    // (`SIGABRT`, `SIGFPE`, `SIGILL`, `SIGINT`, `SIGSEGV`, `SIGTERM`) come
    // from `libc`'s Windows module above, with the CRT's numbers; the rest
    // keep the POSIX numbering (`SIGHUP`, `SIGQUIT`, `SIGKILL` and
    // `SIGWINCH` are the values libuv's `uv/win.h` defines).
    pub const SIGHUP: i32 = 1;
    pub const SIGALRM: i32 = 14;
    pub const SIGBUS: i32 = 10;
    pub const SIGCHLD: i32 = 17;
    pub const SIGCONT: i32 = 18;
    pub const SIGIO: i32 = 29;
    pub const SIGIOT: i32 = 6;
    pub const SIGKILL: i32 = 9;
    pub const SIGPIPE: i32 = 13;
    pub const SIGPROF: i32 = 27;
    pub const SIGQUIT: i32 = 3;
    pub const SIGSTOP: i32 = 19;
    pub const SIGSYS: i32 = 31;
    pub const SIGTRAP: i32 = 5;
    pub const SIGTSTP: i32 = 20;
    pub const SIGTTIN: i32 = 21;
    pub const SIGTTOU: i32 = 22;
    pub const SIGURG: i32 = 23;
    pub const SIGUSR1: i32 = 10;
    pub const SIGUSR2: i32 = 12;
    pub const SIGVTALRM: i32 = 26;
    pub const SIGWINCH: i32 = 28;
    pub const SIGXCPU: i32 = 24;
    pub const SIGXFSZ: i32 = 25;

    // The `stat` mode bits Windows has no equivalent for, and the
    // permission bits it spells differently (`_S_IREAD` and friends are
    // the Windows names for the same nine bits). POSIX numbering.
    pub const S_IFBLK: i32 = 0o060000;
    pub const S_IFIFO: i32 = 0o010000;
    pub const S_IFLNK: i32 = 0o120000;
    pub const S_IFSOCK: i32 = 0o140000;
    pub const S_IRUSR: i32 = 0o400;
    pub const S_IWUSR: i32 = 0o200;
    pub const S_IXUSR: i32 = 0o100;
    pub const S_IRGRP: i32 = 0o040;
    pub const S_IWGRP: i32 = 0o020;
    pub const S_IXGRP: i32 = 0o010;
    pub const S_IROTH: i32 = 0o004;
    pub const S_IWOTH: i32 = 0o002;
    pub const S_IXOTH: i32 = 0o001;
    pub const S_IRWXU: i32 = 0o700;
    pub const S_IRWXG: i32 = 0o070;
    pub const S_IRWXO: i32 = 0o007;

    // The `errno` values Windows' CRT has no name for. POSIX numbering.
    pub const EDQUOT: i32 = 122;
    pub const EMULTIHOP: i32 = 72;
    pub const ENOLINK: i32 = 67;
    pub const ESTALE: i32 = 116;
}

use super::VirtualModule;

/// The module this file implements.
pub(crate) const MODULE: VirtualModule = VirtualModule {
    specifier: "node:constants",
    aliases: &["constants"],
    exports: EXPORTS,
    install_script: INSTALL_SCRIPT,
};

/// Every name the module publishes, in published order.
pub(crate) const EXPORTS: &[&str] = &[
    "O_RDONLY",
    "O_WRONLY",
    "O_RDWR",
    "O_CREAT",
    "O_EXCL",
    "O_NOCTTY",
    "O_TRUNC",
    "O_APPEND",
    "O_NONBLOCK",
    "O_NOFOLLOW",
    "O_DIRECTORY",
    "O_DSYNC",
    "O_SYNC",
    #[cfg(target_os = "macos")]
    "O_SYMLINK",
    "F_OK",
    "R_OK",
    "W_OK",
    "X_OK",
    "EACCES",
    "EADDRINUSE",
    "EADDRNOTAVAIL",
    "EAFNOSUPPORT",
    "EAGAIN",
    "EALREADY",
    "EBADF",
    "EBADMSG",
    "EBUSY",
    "ECANCELED",
    "ECHILD",
    "ECONNABORTED",
    "ECONNREFUSED",
    "ECONNRESET",
    "EDEADLK",
    "EDESTADDRREQ",
    "EDOM",
    "EDQUOT",
    "EEXIST",
    "EFAULT",
    "EFBIG",
    "EHOSTUNREACH",
    "EIDRM",
    "EILSEQ",
    "EINPROGRESS",
    "EINTR",
    "EINVAL",
    "EIO",
    "EISCONN",
    "EISDIR",
    "ELOOP",
    "EMFILE",
    "EMLINK",
    "EMSGSIZE",
    "EMULTIHOP",
    "ENAMETOOLONG",
    "ENETDOWN",
    "ENETRESET",
    "ENETUNREACH",
    "ENFILE",
    "ENOBUFS",
    "ENODATA",
    "ENODEV",
    "ENOENT",
    "ENOEXEC",
    "ENOLCK",
    "ENOLINK",
    "ENOMEM",
    "ENOMSG",
    "ENOPROTOOPT",
    "ENOSPC",
    "ENOSR",
    "ENOSTR",
    "ENOSYS",
    "ENOTCONN",
    "ENOTDIR",
    "ENOTEMPTY",
    "ENOTSOCK",
    "ENOTSUP",
    "ENOTTY",
    "ENXIO",
    "EOPNOTSUPP",
    "EOVERFLOW",
    "EPERM",
    "EPIPE",
    "EPROTO",
    "EPROTONOSUPPORT",
    "EPROTOTYPE",
    "ERANGE",
    "EROFS",
    "ESPIPE",
    "ESRCH",
    "ESTALE",
    "ETIME",
    "ETIMEDOUT",
    "ETXTBSY",
    "EWOULDBLOCK",
    "EXDEV",
    "SIGABRT",
    "SIGALRM",
    "SIGBUS",
    "SIGCHLD",
    "SIGCONT",
    "SIGFPE",
    "SIGHUP",
    "SIGILL",
    #[cfg(target_os = "macos")]
    "SIGINFO",
    "SIGINT",
    "SIGIO",
    "SIGIOT",
    "SIGKILL",
    "SIGPIPE",
    "SIGPROF",
    "SIGQUIT",
    "SIGSEGV",
    "SIGSTOP",
    "SIGSYS",
    "SIGTERM",
    "SIGTRAP",
    "SIGTSTP",
    "SIGTTIN",
    "SIGTTOU",
    "SIGURG",
    "SIGUSR1",
    "SIGUSR2",
    "SIGVTALRM",
    "SIGWINCH",
    "SIGXCPU",
    "SIGXFSZ",
    "S_IFMT",
    "S_IFREG",
    "S_IFDIR",
    "S_IFCHR",
    "S_IFBLK",
    "S_IFIFO",
    "S_IFLNK",
    "S_IFSOCK",
    "S_IRGRP",
    "S_IROTH",
    "S_IRUSR",
    "S_IRWXG",
    "S_IRWXO",
    "S_IRWXU",
    "S_IWGRP",
    "S_IWOTH",
    "S_IWUSR",
    "S_IXGRP",
    "S_IXOTH",
    "S_IXUSR",
    "RTLD_LAZY",
    "RTLD_NOW",
    "RTLD_GLOBAL",
    "RTLD_LOCAL",
    "UV_DIRENT_BLOCK",
    "UV_DIRENT_CHAR",
    "UV_DIRENT_DIR",
    "UV_DIRENT_FIFO",
    "UV_DIRENT_FILE",
    "UV_DIRENT_LINK",
    "UV_DIRENT_SOCKET",
    "UV_DIRENT_UNKNOWN",
    "UV_FS_COPYFILE_EXCL",
    "UV_FS_COPYFILE_FICLONE",
    "UV_FS_COPYFILE_FICLONE_FORCE",
    "UV_FS_O_FILEMAP",
    "UV_FS_SYMLINK_DIR",
    "UV_FS_SYMLINK_JUNCTION",
    "COPYFILE_EXCL",
    "COPYFILE_FICLONE",
    "COPYFILE_FICLONE_FORCE",
    "PRIORITY_ABOVE_NORMAL",
    "PRIORITY_BELOW_NORMAL",
    "PRIORITY_HIGH",
    "PRIORITY_HIGHEST",
    "PRIORITY_LOW",
    "PRIORITY_NORMAL",
];

/// The table itself. The export list above is checked against it.
const TABLE: &[(&str, i64)] = &[
    // The `O_*` open flags. The four the host acts on are node's published
    // values (`fs_descriptors` owns the transcription); the rest are this
    // platform's own, read off its headers.
    ("O_RDONLY", c::O_RDONLY as i64),
    ("O_WRONLY", c::O_WRONLY as i64),
    ("O_RDWR", c::O_RDWR as i64),
    ("O_CREAT", crate::fs_descriptors::O_CREAT as i64),
    ("O_EXCL", crate::fs_descriptors::O_EXCL as i64),
    ("O_NOCTTY", c::O_NOCTTY as i64),
    ("O_TRUNC", crate::fs_descriptors::O_TRUNC as i64),
    ("O_APPEND", crate::fs_descriptors::O_APPEND as i64),
    ("O_NONBLOCK", c::O_NONBLOCK as i64),
    ("O_NOFOLLOW", c::O_NOFOLLOW as i64),
    ("O_DIRECTORY", c::O_DIRECTORY as i64),
    ("O_DSYNC", c::O_DSYNC as i64),
    ("O_SYNC", c::O_SYNC as i64),
    #[cfg(target_os = "macos")]
    ("O_SYMLINK", c::O_SYMLINK as i64),
    // `access(2)` modes, for `fs.accessSync`
    ("F_OK", c::F_OK as i64),
    ("R_OK", c::R_OK as i64),
    ("W_OK", c::W_OK as i64),
    ("X_OK", c::X_OK as i64),
    // The `errno` values an extension compares against `err.code`
    ("EACCES", c::EACCES as i64),
    ("EADDRINUSE", c::EADDRINUSE as i64),
    ("EADDRNOTAVAIL", c::EADDRNOTAVAIL as i64),
    ("EAFNOSUPPORT", c::EAFNOSUPPORT as i64),
    ("EAGAIN", c::EAGAIN as i64),
    ("EALREADY", c::EALREADY as i64),
    ("EBADF", c::EBADF as i64),
    ("EBADMSG", c::EBADMSG as i64),
    ("EBUSY", c::EBUSY as i64),
    ("ECANCELED", c::ECANCELED as i64),
    ("ECHILD", c::ECHILD as i64),
    ("ECONNABORTED", c::ECONNABORTED as i64),
    ("ECONNREFUSED", c::ECONNREFUSED as i64),
    ("ECONNRESET", c::ECONNRESET as i64),
    ("EDEADLK", c::EDEADLK as i64),
    ("EDESTADDRREQ", c::EDESTADDRREQ as i64),
    ("EDOM", c::EDOM as i64),
    ("EDQUOT", c::EDQUOT as i64),
    ("EEXIST", c::EEXIST as i64),
    ("EFAULT", c::EFAULT as i64),
    ("EFBIG", c::EFBIG as i64),
    ("EHOSTUNREACH", c::EHOSTUNREACH as i64),
    ("EIDRM", c::EIDRM as i64),
    ("EILSEQ", c::EILSEQ as i64),
    ("EINPROGRESS", c::EINPROGRESS as i64),
    ("EINTR", c::EINTR as i64),
    ("EINVAL", c::EINVAL as i64),
    ("EIO", c::EIO as i64),
    ("EISCONN", c::EISCONN as i64),
    ("EISDIR", c::EISDIR as i64),
    ("ELOOP", c::ELOOP as i64),
    ("EMFILE", c::EMFILE as i64),
    ("EMLINK", c::EMLINK as i64),
    ("EMSGSIZE", c::EMSGSIZE as i64),
    ("EMULTIHOP", c::EMULTIHOP as i64),
    ("ENAMETOOLONG", c::ENAMETOOLONG as i64),
    ("ENETDOWN", c::ENETDOWN as i64),
    ("ENETRESET", c::ENETRESET as i64),
    ("ENETUNREACH", c::ENETUNREACH as i64),
    ("ENFILE", c::ENFILE as i64),
    ("ENOBUFS", c::ENOBUFS as i64),
    ("ENODATA", c::ENODATA as i64),
    ("ENODEV", c::ENODEV as i64),
    ("ENOENT", c::ENOENT as i64),
    ("ENOEXEC", c::ENOEXEC as i64),
    ("ENOLCK", c::ENOLCK as i64),
    ("ENOLINK", c::ENOLINK as i64),
    ("ENOMEM", c::ENOMEM as i64),
    ("ENOMSG", c::ENOMSG as i64),
    ("ENOPROTOOPT", c::ENOPROTOOPT as i64),
    ("ENOSPC", c::ENOSPC as i64),
    ("ENOSR", c::ENOSR as i64),
    ("ENOSTR", c::ENOSTR as i64),
    ("ENOSYS", c::ENOSYS as i64),
    ("ENOTCONN", c::ENOTCONN as i64),
    ("ENOTDIR", c::ENOTDIR as i64),
    ("ENOTEMPTY", c::ENOTEMPTY as i64),
    ("ENOTSOCK", c::ENOTSOCK as i64),
    ("ENOTSUP", c::ENOTSUP as i64),
    ("ENOTTY", c::ENOTTY as i64),
    ("ENXIO", c::ENXIO as i64),
    ("EOPNOTSUPP", c::EOPNOTSUPP as i64),
    ("EOVERFLOW", c::EOVERFLOW as i64),
    ("EPERM", c::EPERM as i64),
    ("EPIPE", c::EPIPE as i64),
    ("EPROTO", c::EPROTO as i64),
    ("EPROTONOSUPPORT", c::EPROTONOSUPPORT as i64),
    ("EPROTOTYPE", c::EPROTOTYPE as i64),
    ("ERANGE", c::ERANGE as i64),
    ("EROFS", c::EROFS as i64),
    ("ESPIPE", c::ESPIPE as i64),
    ("ESRCH", c::ESRCH as i64),
    ("ESTALE", c::ESTALE as i64),
    ("ETIME", c::ETIME as i64),
    ("ETIMEDOUT", c::ETIMEDOUT as i64),
    ("ETXTBSY", c::ETXTBSY as i64),
    ("EWOULDBLOCK", c::EWOULDBLOCK as i64),
    ("EXDEV", c::EXDEV as i64),
    // Signals, by the numbering `process.on(name, …)` handlers match
    ("SIGABRT", c::SIGABRT as i64),
    ("SIGALRM", c::SIGALRM as i64),
    ("SIGBUS", c::SIGBUS as i64),
    ("SIGCHLD", c::SIGCHLD as i64),
    ("SIGCONT", c::SIGCONT as i64),
    ("SIGFPE", c::SIGFPE as i64),
    ("SIGHUP", c::SIGHUP as i64),
    ("SIGILL", c::SIGILL as i64),
    #[cfg(target_os = "macos")]
    ("SIGINFO", c::SIGINFO as i64),
    ("SIGINT", c::SIGINT as i64),
    ("SIGIO", c::SIGIO as i64),
    ("SIGIOT", c::SIGIOT as i64),
    ("SIGKILL", c::SIGKILL as i64),
    ("SIGPIPE", c::SIGPIPE as i64),
    ("SIGPROF", c::SIGPROF as i64),
    ("SIGQUIT", c::SIGQUIT as i64),
    ("SIGSEGV", c::SIGSEGV as i64),
    ("SIGSTOP", c::SIGSTOP as i64),
    ("SIGSYS", c::SIGSYS as i64),
    ("SIGTERM", c::SIGTERM as i64),
    ("SIGTRAP", c::SIGTRAP as i64),
    ("SIGTSTP", c::SIGTSTP as i64),
    ("SIGTTIN", c::SIGTTIN as i64),
    ("SIGTTOU", c::SIGTTOU as i64),
    ("SIGURG", c::SIGURG as i64),
    ("SIGUSR1", c::SIGUSR1 as i64),
    ("SIGUSR2", c::SIGUSR2 as i64),
    ("SIGVTALRM", c::SIGVTALRM as i64),
    ("SIGWINCH", c::SIGWINCH as i64),
    ("SIGXCPU", c::SIGXCPU as i64),
    ("SIGXFSZ", c::SIGXFSZ as i64),
    // The `S_IF*` mode bits `chmod` calls spell through
    ("S_IFMT", c::S_IFMT as i64),
    ("S_IFREG", c::S_IFREG as i64),
    ("S_IFDIR", c::S_IFDIR as i64),
    ("S_IFCHR", c::S_IFCHR as i64),
    ("S_IFBLK", c::S_IFBLK as i64),
    ("S_IFIFO", c::S_IFIFO as i64),
    ("S_IFLNK", c::S_IFLNK as i64),
    ("S_IFSOCK", c::S_IFSOCK as i64),
    // The `S_I*` permission bits `fs.chmodSync` composes
    ("S_IRGRP", c::S_IRGRP as i64),
    ("S_IROTH", c::S_IROTH as i64),
    ("S_IRUSR", c::S_IRUSR as i64),
    ("S_IRWXG", c::S_IRWXG as i64),
    ("S_IRWXO", c::S_IRWXO as i64),
    ("S_IRWXU", c::S_IRWXU as i64),
    ("S_IWGRP", c::S_IWGRP as i64),
    ("S_IWOTH", c::S_IWOTH as i64),
    ("S_IWUSR", c::S_IWUSR as i64),
    ("S_IXGRP", c::S_IXGRP as i64),
    ("S_IXOTH", c::S_IXOTH as i64),
    ("S_IXUSR", c::S_IXUSR as i64),
    // Dynamic-loader flags. The host does not dlopen, but extensions that
    // build a native addon probe these before deciding to fall back.
    ("RTLD_LAZY", c::RTLD_LAZY as i64),
    ("RTLD_NOW", c::RTLD_NOW as i64),
    ("RTLD_GLOBAL", c::RTLD_GLOBAL as i64),
    ("RTLD_LOCAL", c::RTLD_LOCAL as i64),
    // libuv's dirent types and symlink modes: ABI numbers with no header
    ("UV_DIRENT_BLOCK", 7),
    ("UV_DIRENT_CHAR", 6),
    ("UV_DIRENT_DIR", 2),
    ("UV_DIRENT_FIFO", 4),
    ("UV_DIRENT_FILE", 1),
    ("UV_DIRENT_LINK", 3),
    ("UV_DIRENT_SOCKET", 5),
    ("UV_DIRENT_UNKNOWN", 0),
    ("UV_FS_COPYFILE_EXCL", 1),
    ("UV_FS_COPYFILE_FICLONE", 2),
    ("UV_FS_COPYFILE_FICLONE_FORCE", 4),
    ("UV_FS_O_FILEMAP", 0),
    ("UV_FS_SYMLINK_DIR", 1),
    ("UV_FS_SYMLINK_JUNCTION", 2),
    // `fs.copyFileSync` flags
    ("COPYFILE_EXCL", 1),
    ("COPYFILE_FICLONE", 2),
    ("COPYFILE_FICLONE_FORCE", 4),
    // `os.setPriority` levels, in the conventional nice-value units
    ("PRIORITY_ABOVE_NORMAL", -7),
    ("PRIORITY_BELOW_NORMAL", 10),
    ("PRIORITY_HIGH", -14),
    ("PRIORITY_HIGHEST", -20),
    ("PRIORITY_LOW", 19),
    ("PRIORITY_NORMAL", 0),
];

/// The object the host publishes at boot.
///
/// It holds no logic: one op fetches the table and the script turns the
/// pairs into properties, in the order Rust handed them over, so
/// `Object.keys(constants)` is stable rather than whatever a hash map
/// iterates in.
const INSTALL_SCRIPT: &str = r#"
(() => {
  const mod = {};
  for (const entry of globalThis.__pi_node_call("constants.table", {})) {
    mod[entry[0]] = entry[1];
  }
  mod.default = mod;
  globalThis.__pi_virtual_modules["node:constants"] = mod;
  globalThis.__pi_virtual_modules["constants"] = mod;
})();
"#;

/// `constants.table`: the whole module as `[name, value]` pairs.
pub(crate) fn table() -> Vec<(String, i64)> {
    TABLE
        .iter()
        .map(|(name, value)| ((*name).to_string(), *value))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reason this file reads from `libc` rather than carrying numbers:
    /// an extension composes these into a flag word and hands it to
    /// `open(2)`. If the table and the platform disagree, the disagreement is
    /// invisible until a real file operation misbehaves.
    ///
    /// The four flags the host *acts on* are the exception, and they are
    /// pinned to one vocabulary on every platform — see the module doc.
    #[test]
    fn the_flag_values_are_this_platform_s_unless_the_host_honours_them() {
        let table = table();
        let value = |name: &str| {
            table
                .iter()
                .find(|(entry, _)| entry == name)
                .map(|(_, value)| *value)
                .unwrap_or_else(|| panic!("`{name}` is missing"))
        };
        for name in ["O_SYNC", "O_DSYNC"] {
            assert_eq!(
                value(name),
                match name {
                    "O_SYNC" => c::O_SYNC as i64,
                    _ => c::O_DSYNC as i64,
                },
                "`{name}` must be this platform's value, not a written-out one"
            );
        }
        // The four the host interprets: node's published numbers, so that a
        // flag word means the same thing on every platform the host runs on.
        assert_eq!(value("O_CREAT"), crate::fs_descriptors::O_CREAT as i64);
        assert_eq!(value("O_EXCL"), crate::fs_descriptors::O_EXCL as i64);
        assert_eq!(value("O_TRUNC"), crate::fs_descriptors::O_TRUNC as i64);
        assert_eq!(value("O_APPEND"), crate::fs_descriptors::O_APPEND as i64);
        assert_eq!(value("EACCES"), c::EACCES as i64);
        assert_eq!(value("ENOENT"), c::ENOENT as i64);
        assert_eq!(value("R_OK"), c::R_OK as i64);
    }

    /// The number that would have caught the Linux-values-on-macOS bug as a
    /// test rather than as a `graceful-fs` failure report — and, now, the
    /// numbers that pin the four flags the host honours to a single
    /// vocabulary on every platform. The recording
    /// (`tests/fixtures/fs_descriptors_node.json`) was taken on macOS and is
    /// replayed on Linux too, so the values cannot be the platform's.
    #[cfg(unix)]
    #[test]
    fn the_open_flags_are_the_published_ones_on_every_platform() {
        let table = table();
        let value = |name: &str| {
            table
                .iter()
                .find(|(entry, _)| entry == name)
                .map(|(_, value)| *value)
                .unwrap_or_else(|| panic!("`{name}` is missing"))
        };
        assert_eq!(value("O_CREAT"), 512);
        assert_eq!(value("O_EXCL"), 2048);
        assert_eq!(value("O_TRUNC"), 1024);
        assert_eq!(value("O_APPEND"), 8);
        // Linux `O_APPEND` is 0o2000 and `O_CREAT` is 0o100. If either comes
        // back, the table has gone back to literals.
        assert_ne!(value("O_APPEND"), 0o2000);
        assert_ne!(value("O_CREAT"), 0o100);
    }

    #[test]
    fn the_export_list_is_the_table() {
        // The host compares the published names against `EXPORTS` at every
        // boot, so a name added to one and not the other is a load error.
        // This keeps them from drifting in the other direction: a value in
        // the table that nobody can import.
        assert_eq!(EXPORTS.len(), TABLE.len());
        for (name, _) in TABLE {
            assert!(
                EXPORTS.contains(name),
                "`{name}` is in the table but not in the export list"
            );
        }
        for name in EXPORTS {
            assert!(
                TABLE.iter().any(|(table_name, _)| table_name == name),
                "`{name}` is exported but has no value"
            );
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn the_open_flags_carry_the_values_a_caller_composes() {
        let table = table();
        let value = |name: &str| {
            table
                .iter()
                .find(|(entry, _)| entry == name)
                .map(|(_, value)| *value)
                .unwrap_or_else(|| panic!("`{name}` is missing"))
        };
        // `graceful-fs`' lstat: O_RDONLY | O_SYMLINK, through
        // `fs.openSync`.
        assert_eq!(value("O_RDONLY") | value("O_SYMLINK"), c::O_SYMLINK as i64);
        assert_eq!(
            value("O_CREAT") | value("O_EXCL") | value("O_WRONLY"),
            (crate::fs_descriptors::O_CREAT
                | crate::fs_descriptors::O_EXCL
                | c::O_WRONLY as u32) as i64
        );
        assert_eq!(value("S_IFMT") & value("S_IFREG"), value("S_IFREG"));
    }
}
