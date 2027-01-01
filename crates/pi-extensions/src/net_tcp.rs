//! `node:net`'s transport: real TCP connections and real listeners.
//!
//! This file knows nothing about JavaScript, about the `node:net` module
//! object, or about `stream.Duplex`. It is the split [`crate::http_server`]
//! draws for `node:http`, for the same reason: binding a port, resolving a
//! name, connecting, reading and writing bytes are host work, while the
//! class an extension sees has to be a JavaScript value.
//!
//! # Why `std::net` and not `tokio::net`
//!
//! The host already runs a `tokio` runtime, so `tokio::net::TcpStream` was
//! the obvious answer and it is the wrong one. This engine is
//! single-threaded by construction: every extension's promises are driven
//! from one `AsyncRuntime`, and `Ctx::spawn` is how Rust hands work back to
//! it. An `async` socket needs its executor polled from somewhere, and the
//! only somewhere is that same loop — so an async transport would have to
//! borrow the engine's task queue to make progress, and a socket that cannot
//! be read while the engine is busy is a socket that stalls the extension
//! that opened it.
//!
//! `std::net` is blocking and thread-oriented, and the cost of that is one
//! OS thread per connection. That is the same trade [`crate::web_socket`]
//! makes and the same trade `tiny_http` makes inside
//! [`crate::http_server`]. The thread count is bounded by how many sockets
//! one extension opens, and the alternative costs a second runtime.
//!
//! # Why one thread per connection and not one per listener
//!
//! A listener only accepts; a connection reads. Merging them would mean one
//! thread doing `accept` *and* every established socket's `read`, so a slow
//! peer on connection 3 would stop connections 4 and 5 from being accepted.
//! Splitting them costs one thread per connection and makes the two failure
//! modes independent — the property that matters when an extension opens a
//! server and then talks to three clients from it.
//!
//! # The read/command loop
//!
//! One thread owns a `TcpStream` and does two things: drain the outbound
//! command queue, and read. `std` has no `select`, so the read carries a
//! short timeout and a timeout is simply another turn of the loop — which is
//! what [`crate::web_socket`] already does and why this file's shape looks
//! like that one's. The tick is [`READ_TICK`]. The alternative
//! (`set_reading` plus a waker) is a platform-specific epoll/kqueue binding,
//! and this crate is `#![forbid(unsafe_code)]`.
//!
//! # What is `std`'s and what is a library's
//!
//! Resolution is `ToSocketAddrs` — which is `getaddrinfo`, which is the
//! system resolver and the system `/etc/hosts`; there is no second DNS to
//! write or to disagree with. `TcpStream` is the connection, `TcpListener`
//! is the listener, and `set_nodelay` is the one socket option `std` has.
//! The three node exposes that it does not — `setKeepAlive(enable,
//! initialDelay)` in both halves, and `setTypeOfService` — are
//! `setsockopt(2)` calls, and `socket2` is the crate that already wraps
//! the whole option surface, so they are `TcpKeepalive::with_time` and
//! `set_tos_v4` rather than a `setsockopt` binding of our own.
//!
//! The one remaining gap is a portable `errno → "ECONNREFUSED"`, which no
//! crate in reach provides and which [`code_for`] closes by mapping
//! `io::ErrorKind` — the portable half — while the raw `errno` passes
//! through untouched so a caller sees the same number node does here.

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
// Unix domain sockets are an AF_UNIX family: Linux and macOS have them,
// Windows does not (it has named pipes instead, which are a different
// object with a different lifetime). The `Unix` arms below are therefore
// compiled only where the types exist, and the pipe entry points answer
// `ENOTSUP` on Windows rather than pretending a socket was opened.
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use socket2::{SockRef, TcpKeepalive};

/// How long a connection thread's read waits before it goes back to the
/// command queue.
///
/// This is the latency floor on `destroy()` and `end()` during an idle
/// read, and on `write()` while the peer is not sending. 2ms is below what
/// a test or a terminal notices and far above the syscall rate that would
/// show up in a profile: 500 wakeups per second per connection.
const READ_TICK: Duration = Duration::from_millis(2);

/// The largest read a connection thread performs in one call.
///
/// Node reads up to 64 KiB per `read()` on a stream socket, and a `Socket`
/// has no larger natural unit, so this is a scheduling choice rather than a
/// limit: a bigger buffer is fewer `Data` events, and one TCP segment per
/// event is closer to what an extension's `'data'` handler expects.
const READ_CHUNK: usize = 64 * 1024;

/// One end of a connection, whichever family it is.
///
/// `node:net` has two of them and they are the same API over different
/// syscalls, so the alternative is two parallel copies of the read/command
/// loop. `std` already provides both — [`std::net::TcpStream`] and
/// [`std::os::unix::net::UnixStream`] — and both implement `AsFd`, so the
/// `socket2` options below work on either without a second call site.
///
/// The methods are the four the loop uses, each a `match`. A pipe has no
/// `SocketAddr`, so [`Stream::endpoints`] answers `None` for one end rather
/// than inventing an address: node's `address()` on a pipe returns the
/// *path*, which is [`Connection::path`], and a socket that reported
/// `0.0.0.0:0` for a pipe would be a second opinion about a thing that has
/// no such answer.
enum Stream {
    Tcp(TcpStream),
    /// An AF_UNIX socket. Only the platforms that have the family carry
    /// this variant; on Windows a pipe path is refused at the door
    /// (`dial_pipe` / `bind_pipe`) instead of being opened as something
    /// that is not a socket.
    #[cfg(unix)]
    Unix(UnixStream),
    /// A TLS session over a TCP socket.
    ///
    /// `rustls::StreamOwned` rather than a tokio TLS stream, and that is the
    /// whole reason `node:tls` is possible here: this module's connection
    /// loop is *poll-based and synchronous* — `Stream::read` delegates to
    /// `std::io::Read` and the loop handles `WouldBlock` against a read tick
    /// — and `StreamOwned` is the one rustls type that answers through those
    /// same `std` traits. A `tokio-rustls` stream is async-only and would
    /// need a second connection loop with its own copy of the half-open,
    /// pause, timeout and event semantics.
    ///
    /// The socket underneath stays non-blocking, so a `read` that would park
    /// returns `WouldBlock` exactly as the plain-TCP arm does, and the
    /// handshake is driven to completion by `dial_tls` before the loop
    /// starts rather than lazily on the first write.
    ///
    /// It sits behind a `Mutex` for one reason: `rustls` implements `Read`
    /// and `Write` for `StreamOwned` itself, where `std` implements them for
    /// `&TcpStream` — so the shared-borrow trick the other two arms use does
    /// not apply, and the mutex is what turns `&self` back into the `&mut`
    /// those traits want. There is exactly one thread here (the connection
    /// thread owns the stream), so the lock is never contended.
    Tls(Box<std::sync::Mutex<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>>),
}

impl Stream {
    fn endpoints(&self) -> (Option<SocketAddr>, Option<SocketAddr>) {
        match self {
            Self::Tcp(stream) => (stream.local_addr().ok(), stream.peer_addr().ok()),
            #[cfg(unix)]
            Self::Unix(_) => (None, None),
            // The same two ends as the plain socket: TLS is a layer over it,
            // not a different endpoint.
            Self::Tls(stream) => {
                let stream = stream.lock().expect("tls stream lock");
                (stream.sock.local_addr().ok(), stream.sock.peer_addr().ok())
            }
        }
    }

    fn set_read_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.set_read_timeout(timeout),
            #[cfg(unix)]
            Self::Unix(stream) => stream.set_read_timeout(timeout),
            Self::Tls(stream) => stream
                .lock()
                .expect("tls stream lock")
                .sock
                .set_read_timeout(timeout),
        }
    }

    fn set_nodelay(&self, no_delay: bool) -> std::io::Result<()> {
        // `TCP_NODELAY` is a TCP option. Node's `setNoDelay` on a pipe is a
        // no-op rather than an error, because a pipe has no segments to
        // coalesce, so answering `Ok` is the same answer.
        match self {
            Self::Tcp(stream) => stream.set_nodelay(no_delay),
            #[cfg(unix)]
            Self::Unix(_) => Ok(()),
            Self::Tls(stream) => stream
                .lock()
                .expect("tls stream lock")
                .sock
                .set_nodelay(no_delay),
        }
    }

    fn write_all(&self, bytes: &[u8]) -> std::io::Result<()> {
        // `std` implements `Write` for `&TcpStream` and `&UnixStream`, so a
        // shared borrow is enough -- but `Write::write_all` takes `&mut
        // self`, which means a mutable *binding* to that shared borrow
        // rather than a mutable socket. That is what lets the read/command
        // loop hold the stream by shared reference and still read and write
        // it, which is the whole reason this is an enum of references'
        // targets rather than a `&mut` in the signature.
        match self {
            Self::Tcp(stream) => {
                let mut handle: &TcpStream = stream;
                handle.write_all(bytes)
            }
            #[cfg(unix)]
            Self::Unix(stream) => {
                let mut handle: &UnixStream = stream;
                handle.write_all(bytes)
            }
            // `rustls::StreamOwned` implements `std::io::Write`, so this is
            // the same shape as the two above — and it is why the TLS arm
            // needs no separate write path: a record is written by the same
            // `write_all` the loop already calls.
            Self::Tls(stream) => stream.lock().expect("tls stream lock").write_all(bytes),
        }
    }

    fn shutdown_write(&self) -> std::io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.shutdown(Shutdown::Write),
            #[cfg(unix)]
            Self::Unix(stream) => stream.shutdown(Shutdown::Write),
            // The transport's half-close, not a TLS `close_notify`: node's
            // `end()` on a TLS socket sends the close-notify through
            // `write_all` and then half-closes, and doing the half-close
            // here would skip the record.
            Self::Tls(stream) => stream
                .lock()
                .expect("tls stream lock")
                .sock
                .shutdown(Shutdown::Write),
        }
    }

    fn shutdown_both(&self) -> std::io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.shutdown(Shutdown::Both),
            #[cfg(unix)]
            Self::Unix(stream) => stream.shutdown(Shutdown::Both),
            Self::Tls(stream) => stream
                .lock()
                .expect("tls stream lock")
                .sock
                .shutdown(Shutdown::Both),
        }
    }
}

impl Stream {
    fn read(&self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(stream) => {
                let mut handle: &TcpStream = stream;
                handle.read(buffer)
            }
            #[cfg(unix)]
            Self::Unix(stream) => {
                let mut handle: &UnixStream = stream;
                handle.read(buffer)
            }
            // A TLS read is a record read: rustls buffers, decrypts and
            // returns plaintext, and a socket with no bytes ready returns
            // `WouldBlock` exactly as the plain arm does — which is what the
            // connection loop's tick already handles.
            Self::Tls(stream) => stream.lock().expect("tls stream lock").read(buffer),
        }
    }
}

/// A bound endpoint, whichever family it is.
///
/// The split from [`Stream`] is the same reason it exists there: a listener
/// only accepts, and the accept loop is written once.
enum Bound {
    Tcp(TcpListener),
    /// An AF_UNIX listener. See [`Stream::Unix`] for why the variant is
    /// unix-only.
    #[cfg(unix)]
    Unix(UnixListener),
}

impl Bound {
    fn set_nonblocking(&self, nonblocking: bool) -> std::io::Result<()> {
        match self {
            Self::Tcp(listener) => listener.set_nonblocking(nonblocking),
            #[cfg(unix)]
            Self::Unix(listener) => listener.set_nonblocking(nonblocking),
        }
    }

    /// One `accept`, whichever family it is. The `remote` is the peer's
    /// IP endpoint, or `None` for a pipe — a pipe connection has no peer
    /// address, only a path on the other end that `std` does not expose.
    fn accept(&self) -> std::io::Result<(Stream, Option<SocketAddr>)> {
        match self {
            Self::Tcp(listener) => listener
                .accept()
                .map(|(stream, remote)| (Stream::Tcp(stream), Some(remote))),
            #[cfg(unix)]
            Self::Unix(listener) => listener
                .accept()
                .map(|(stream, _)| (Stream::Unix(stream), None)),
        }
    }

    /// The bound TCP address, or `None` for a pipe, which has no port.
    fn tcp_addr(&self) -> Option<SocketAddr> {
        match self {
            Self::Tcp(listener) => listener.local_addr().ok(),
            #[cfg(unix)]
            Self::Unix(_) => None,
        }
    }
}

/// `readyState`, as numbers the fragment renders. These are not node's
/// constants — node uses strings — but they are the same four states in the
/// same order, and the string lives in the fragment.
pub(crate) const OPENING: u8 = 0;
pub(crate) const OPEN: u8 = 1;
/// The write half is closed and the read half is still open, which is what
/// `end()` produces and what `allowHalfOpen: true` makes survive the
/// peer's `FIN`.
pub(crate) const READ_ONLY: u8 = 2;
pub(crate) const CLOSED: u8 = 3;

/// A socket failure, in the shape node reports one.
#[derive(Clone, Debug)]
pub(crate) struct NetError {
    /// Node's `error.code` — `ECONNREFUSED`, `EADDRINUSE`, and so on.
    pub(crate) code: String,
    /// The platform `errno`, negated into libuv's own sign convention.
    ///
    /// Node does not report the number the C library sets; it reports what
    /// `uv_translate_sys_error` produced, and that function returns the
    /// negation on purpose so a failure can never be confused with a
    /// success the caller ignored. Measured on node v24.16.0, a refused
    /// connection to loopback port 1 reports `errno === -61` where the raw
    /// `os error 61` is what `std` hands back. The sign is not cosmetic: an
    /// extension that does `if (err.errno < 0)` is checking precisely that
    /// this is a failure, and a positive number would answer the other way.
    pub(crate) errno: i32,
    /// Node's `error.syscall` — `connect`, `bind`, `read`, `write`.
    pub(crate) syscall: String,
    /// Node's `error.message`, assembled here because the address and port
    /// are here: `connect ECONNREFUSED 127.0.0.1:1`. It is deliberately not
    /// `io::Error`'s, which spells the same failure
    /// `Connection refused (os error 61)`.
    pub(crate) message: String,
    /// Node's `error.address`, when the failure was about one.
    pub(crate) address: Option<String>,
    /// Node's `error.port`, when the failure was about one.
    pub(crate) port: Option<u16>,
}

impl NetError {
    /// A failure that is not a syscall — a name that does not resolve, a
    /// server that is not running.
    pub(crate) fn new(code: &str, syscall: &str, message: String) -> Self {
        Self {
            code: code.to_string(),
            // `-1` is node's own "no errno" value, and it is what a
            // synthetic error reports.
            errno: -1,
            syscall: syscall.to_string(),
            message,
            address: None,
            port: None,
        }
    }

    fn from_io(error: &std::io::Error, syscall: &str, address: &str, port: u16) -> Self {
        let code = code_for(error);
        Self {
            code: code.to_string(),
            errno: negated_errno(error),
            syscall: syscall.to_string(),
            message: format!("{syscall} {code} {address}:{port}"),
            address: Some(address.to_string()),
            port: Some(port),
        }
    }

    /// A pipe failure, which node words differently from an IP one.
    ///
    /// The IP form is `{syscall} {code} {address}:{port}` because there is
    /// a port to name. A pipe has none, and node substitutes the system's
    /// own description of the errno: measured on node v24.16.0,
    /// `listen` on a taken path says `listen EADDRINUSE: address already in
    /// use /tmp/taken` — a colon, the `strerror` text in lower case, and
    /// then the path. There is no `:0` to print and no `address:port`
    /// pair, so the IP format would report a port the call never had.
    fn from_io_pipe(error: &std::io::Error, syscall: &str, path: &std::path::Path) -> Self {
        let code = code_for(error);
        Self {
            code: code.to_string(),
            errno: negated_errno(error),
            syscall: syscall.to_string(),
            message: format!(
                "{syscall} {code}: {} {path}",
                os_description(error),
                path = path.to_string_lossy()
            ),
            address: Some(path.to_string_lossy().into_owned()),
            port: None,
        }
    }
}

/// libuv's sign convention for `errno`.
///
/// `map_or(-1, ...)` rather than negating a `None` into `0`, because `-1`
/// is libuv's own "no errno" and `0` would read as a success.
fn negated_errno(error: &std::io::Error) -> i32 {
    error.raw_os_error().map_or(-1, |code| -code)
}

/// The system's own words for an `errno`, in the case node prints them.
///
/// `io::Error`'s `Display` is `strerror` with `(os error 48)` appended and
/// capitalised; node prints the same text lower-cased and without the
/// number. Measured on node v24.16.0, a refused pipe connect says
/// `connect ENOENT: no such file or directory /tmp/absent` where `io::Error`
/// says `No such file or directory (os error 2)`. An extension that
/// surfaces the message to a user sees the difference.
fn os_description(error: &std::io::Error) -> String {
    let text = error.to_string();
    let trimmed = match text.find(" (os error ") {
        Some(at) => &text[..at],
        None => text.as_str(),
    };
    trimmed.to_lowercase()
}

impl std::fmt::Display for NetError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

/// Node's `error.code` for an `io::Error`.
///
/// `ErrorKind` is the portable half of the answer and covers every failure
/// a socket operation produces in practice. The mapping is spelled out
/// rather than derived because it cannot be derived: there is no portable
/// `errno → "ECONNREFUSED"` in `std`, `ErrorKind` is the closest thing
/// there is, and each arm below is measured in `tests/net_tcp.rs` rather
/// than assumed.
fn code_for(error: &std::io::Error) -> &'static str {
    match error.kind() {
        ErrorKind::ConnectionRefused => "ECONNREFUSED",
        ErrorKind::ConnectionReset | ErrorKind::UnexpectedEof => "ECONNRESET",
        ErrorKind::ConnectionAborted => "ECONNABORTED",
        ErrorKind::NotConnected => "ENOTCONN",
        ErrorKind::AddrInUse => "EADDRINUSE",
        ErrorKind::AddrNotAvailable => "EADDRNOTAVAIL",
        ErrorKind::PermissionDenied => "EACCES",
        ErrorKind::TimedOut => "ETIMEDOUT",
        ErrorKind::NetworkUnreachable => "ENETUNREACH",
        ErrorKind::NetworkDown => "ENETDOWN",
        ErrorKind::BrokenPipe => "EPIPE",
        _ => "UNKNOWN",
    }
}

/// What a connection thread sends to the JavaScript side.
///
/// A tagged enum rather than a JSON string, unlike
/// [`crate::http_server::HttpEvent`]: a request has arbitrary headers, and a
/// socket event has three shapes of which only the byte payload has
/// content — so the bytes cross as `Vec<u8>` and the fragment decides
/// whether to hand them over as a `Buffer` or to decode them.
#[derive(Debug)]
pub(crate) enum NetEvent {
    /// An outbound connection is established. Carries both ends because
    /// node reports `localAddress` / `remoteAddress` from the first tick.
    ///
    /// Not sent for an accepted socket: node emits no `connect` for a
    /// connection a server handed it, and an extension that listens for
    /// one would see an event node never emits.
    Connected {
        local: Option<SocketAddr>,
        remote: Option<SocketAddr>,
        /// The pipe this socket is on, for a connection that is not on an
        /// IP socket at all. Node's `address()` answers this instead of an
        /// `{address, family, port}` triple, so it crosses the bridge with
        /// the event rather than being recovered from the socket later.
        path: Option<String>,
    },
    /// Bytes arrived.
    Data(Vec<u8>),
    /// The peer closed its write half. `allowHalfOpen: false` turns this
    /// into a full close; the fragment decides, because the flag is a
    /// JavaScript-visible option.
    End,
    /// The idle timeout armed by `setTimeout(milliseconds)` fired. The
    /// fragment is what turns it into an emitted `timeout` **and** the
    /// `destroy()` node does with it, because the flag is observable
    /// (`socket.destroyed` right after).
    Timeout,
    /// The connection is finished. `had_error` is node's `close` argument.
    Close { had_error: bool },
    /// A failure. Always followed by [`NetEvent::Close`], the way node
    /// always emits `error` before `close`.
    Error(NetError),
    /// A server accepted a connection. The handle is a `Socket` the
    /// fragment builds around it: the accept thread has no way to make a
    /// JavaScript object, and the connection itself is already live.
    Accepted {
        handle: u64,
        local: Option<SocketAddr>,
        remote: Option<SocketAddr>,
        /// The pipe the server is listening on, for `Server.address()`.
        path: Option<String>,
    },
    /// A listener stopped.
    ServerClosed,
}

/// A command the JavaScript side sends down to the connection thread.
pub(crate) enum Command {
    /// Write these bytes. An empty `Vec` is `write("")`, which node treats
    /// as a successful no-op rather than a shutdown.
    Write(Vec<u8>),
    /// Close the write half. The read half stays open if the peer keeps
    /// sending, which is what `end()` means.
    End,
    /// Stop reading until [`Command::Resume`].
    ///
    /// A real backpressure signal rather than a JS-side buffer decision:
    /// the kernel socket buffer is what stops filling.
    Pause,
    Resume,
    SetNoDelay(bool),
    SetKeepAlive(bool, u64),
    SetTypeOfService(i32),
    /// Arm the idle timer, in milliseconds. `0` disarms it.
    SetTimeout(u64),
    /// Close both halves now.
    Destroy,
}

/// One end of a connection, in the form the JS side reads synchronously.
///
/// Everything here is an atomic or a short mutex because criterion 3 of
/// §5.46.1 is that `readyState` / `bytesRead` / `localAddress` and the rest
/// are readable **synchronously** from a getter, with no await and no
/// microtask hop. A connection thread updates these; a JS getter reads them
/// through [`TcpRegistry::info`].
#[derive(Debug)]
struct Connection {
    commands: Sender<Command>,
    /// The armed idle timeout, in milliseconds; `0` means none.
    timeout_ms: AtomicI64,
    state: AtomicU8,
    destroyed: AtomicBool,
    bytes_read: AtomicU64,
    bytes_written: AtomicU64,
    local: Mutex<Option<SocketAddr>>,
    remote: Mutex<Option<SocketAddr>>,
    /// The pipe this connection is on, when it is on one.
    path: Mutex<Option<String>>,
    /// Node's `pending`: true from `connect()` until the connection is
    /// established *or* fails. It is not `connecting`, and the difference
    /// is observable — `pending` also covers the resolving phase.
    pending: AtomicBool,
    /// Whether the read half stays open after the peer's `FIN`.
    allow_half_open: AtomicBool,
    /// Whether a `pause()` is in effect.
    paused: AtomicBool,
    /// Whether the write half is still open. `end()` closes it, and a
    /// socket that has ended its write side is `readOnly` rather than
    /// `open` — measured on node v24.16.0, `readyState` is `"readOnly"`
    /// from the `end()` call until the peer's `FIN` arrives, which is the
    /// window in which a second `write()` is a `write after end` error.
    /// Written on the command path rather than in the connection thread
    /// for the same reason `destroy` is: the getter is read by the caller
    /// of `end()`, before any thread has been scheduled.
    write_open: AtomicBool,
    /// The type-of-service byte, `-1` until `setTypeOfService` says one.
    type_of_service: AtomicI64,
    /// The listener's live-connection counter, when this connection is one
    /// it accepted.
    ///
    /// Held here rather than in the spawning thread so the decrement can
    /// happen at the moment the `Close` goes out rather than when the
    /// thread happens to be scheduled out. `getConnections` is read by an
    /// extension that has just been told the *client* is gone, and the
    /// server's own teardown runs on another thread: counting the teardown
    /// rather than the close made the number a race, and the same
    /// differential passed or failed depending on how loaded the machine
    /// was.
    listener_live: Mutex<Option<Arc<AtomicI64>>>,
    /// This connection's own event channel.
    ///
    /// Not the server's. An accepted connection's `Socket` does not exist
    /// until JavaScript has been told about it and has had a chance to build
    /// one, so its events cannot ride the listener's channel: the listener
    /// would deliver them to a `Server` that has no case for them, and the
    /// socket would never see the byte it was handed. The channel is
    /// therefore created with the connection and *buffered* until
    /// [`Connection::take_inbox`] hands the receiver to
    /// `host_net_attach`, which is what preserves the order the transport
    /// saw rather than the order JavaScript happened to be ready in.
    sink: Mutex<Option<tokio::sync::mpsc::UnboundedSender<NetEvent>>>,
    inbox: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<NetEvent>>>,
}

impl Connection {
    /// Create a connection together with the event channel its own
    /// `Socket` will read.
    ///
    /// Both halves are parked here rather than handed out, because the
    /// reader for an accepted connection does not exist yet: the
    /// `Socket` that would own it is built in JavaScript *after* the
    /// `Accepted` event. The receiving half is therefore taken by
    /// [`Connection::take_inbox`] -- from `connect` for an outbound
    /// connection, from [`TcpRegistry::attach`] for an accepted one -- and
    /// everything sent before that is buffered rather than lost.
    fn new(commands: Sender<Command>, allow_half_open: bool, pending: bool) -> Self {
        let (sink, inbox) = tokio::sync::mpsc::unbounded_channel();
        Self {
            commands,
            timeout_ms: AtomicI64::new(0),
            state: AtomicU8::new(OPENING),
            destroyed: AtomicBool::new(false),
            bytes_read: AtomicU64::new(0),
            bytes_written: AtomicU64::new(0),
            local: Mutex::new(None),
            remote: Mutex::new(None),
            path: Mutex::new(None),
            pending: AtomicBool::new(pending),
            allow_half_open: AtomicBool::new(allow_half_open),
            paused: AtomicBool::new(false),
            write_open: AtomicBool::new(true),
            type_of_service: AtomicI64::new(-1),
            listener_live: Mutex::new(None),
            sink: Mutex::new(Some(sink)),
            inbox: Mutex::new(Some(inbox)),
        }
    }

    /// Hand one event to whoever is reading this connection.
    ///
    /// `false` means the reader is gone, which is the connection's end: a
    /// dropped `Function` on the JavaScript side is the same signal as a
    /// peer that went away, and the read loop uses it to stop rather than
    /// to spin on a channel nobody drains.
    fn send(&self, event: NetEvent) -> bool {
        match self.sink.lock().as_ref() {
            Some(sender) => sender.send(event).is_ok(),
            None => false,
        }
    }

    /// Take the receiving half, once. A second `attach` for the same
    /// connection gets `None`, so two dispatchers cannot both claim the
    /// same socket's events.
    fn take_inbox(&self) -> Option<tokio::sync::mpsc::UnboundedReceiver<NetEvent>> {
        self.inbox.lock().take()
    }

    /// Leave the listener's count, once.
    ///
    /// `fetch_update` rather than `fetch_sub` because the counter is shared
    /// and a second call must not wrap it: a wrapped `i64` reads as a
    /// plausible-looking negative count instead of a bug, and
    /// `getConnections` would report it without complaint.
    fn leave_listener_count(&self) {
        let live = self.listener_live.lock().take();
        if let Some(live) = live {
            let _ = live.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                Some(count.saturating_sub(1))
            });
        }
    }
}

/// `tls.connect`'s own options, when the connection is a TLS one.
#[derive(Clone, Debug)]
pub(crate) struct TlsOptions {
    /// The name the certificate must be valid for — node's `servername`,
    /// which defaults to `host` and is the SNI extension.
    pub(crate) servername: String,
    /// `rejectUnauthorized: false` — node's escape hatch for a self-signed
    /// endpoint, and the only way to connect to one without installing its
    /// CA.
    pub(crate) reject_unauthorized: bool,
}

/// What `connect` was asked to do.
#[derive(Clone, Debug)]
pub(crate) struct ConnectOptions {
    /// A pipe to connect to instead of an IP endpoint. Node's rule is that
    /// a first argument that is not a number is a path, and the host
    /// silently drops `port` when both are given — so this is `Some` or it
    /// is nothing, and there is no precedence to implement.
    pub(crate) path: Option<PathBuf>,
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) allow_half_open: bool,
    pub(crate) no_delay: Option<bool>,
    pub(crate) keep_alive: Option<(bool, u64)>,
    /// `Some` when this is a TLS connection. `node:tls` sets it; `node:net`
    /// never does, which is the whole difference between the two modules'
    /// `connect`.
    pub(crate) tls: Option<TlsOptions>,
}

/// What `listen` was asked to do.
#[derive(Clone, Debug)]
pub(crate) struct ListenOptions {
    /// A pipe to bind instead of a port. See [`ConnectOptions::path`]: the
    /// same rule, and the same reason there is no precedence to implement.
    pub(crate) path: Option<PathBuf>,
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) allow_half_open: bool,
    pub(crate) no_delay: Option<bool>,
    pub(crate) keep_alive: Option<(bool, u64)>,
    /// Bind an IPv6 socket only, which is node's `ipv6Only`.
    pub(crate) ipv6_only: bool,
}

struct Listener {
    /// Stops the accept loop. Read on every turn, and the non-blocking
    /// accept is what makes the loop notice within one tick.
    ///
    /// The accept thread's `JoinHandle` is deliberately not kept. The
    /// thread parks in `accept`, which has no timeout, so joining it would
    /// block the engine for as long as the peer takes to notice; the flag
    /// plus the non-blocking accept is what ends it, and the port is
    /// released the moment the loop returns. `http_server.rs` keeps a
    /// handle because its accept thread has a timeout and can therefore be
    /// joined; this one cannot.
    shutdown: Arc<AtomicBool>,
    /// The bound IP address, or `None` for a pipe.
    address: Option<SocketAddr>,
    /// The pipe this listener is bound to, for `Server.address()`.
    path: Option<String>,
    /// Live accepted connections, for `close()`'s "wait for the drain" and
    /// `getConnections`.
    live: Arc<AtomicI64>,
}

/// Every TCP connection and listener one runtime is holding.
///
/// Per-runtime, like [`crate::web_socket::SocketStore`] and
/// [`crate::http_server::HttpServers`]: a second extension in the same host
/// cannot address the first one's sockets, and a dropped host cannot leave a
/// thread holding a file descriptor.
#[derive(Clone, Default)]
pub(crate) struct TcpRegistry {
    inner: Arc<Inner>,
}

struct Inner {
    /// Both counters start at **1**, not at `Default`'s zero, and that is
    /// the whole reason this type does not derive `Default`.
    ///
    /// The fragment reads id `0` as "there is no such socket" — which is
    /// what a `Socket` that never connected is, what `Server.address()`
    /// returns `null` for, and what a `write` on a destroyed socket has to
    /// be idempotent against. A counter that handed out 0 for the first
    /// live object would make a real one look absent, and the symptom
    /// would be a `null` reaching the fragment three call sites later.
    next_connection: AtomicU64,
    next_listener: AtomicU64,
    connections: Mutex<HashMap<u64, Arc<Connection>>>,
    listeners: Mutex<HashMap<u64, Arc<Listener>>>,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            next_connection: AtomicU64::new(1),
            next_listener: AtomicU64::new(1),
            connections: Mutex::new(HashMap::new()),
            listeners: Mutex::new(HashMap::new()),
        }
    }
}

impl TcpRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn insert(&self, connection: Arc<Connection>) -> u64 {
        // 1, not 0: the fragment reads handle `0` as "no such socket", which
        // is what a `Socket` that never connected is, and what a `write` on
        // a destroyed socket has to be idempotent against.
        let handle = self.inner.next_connection.fetch_add(1, Ordering::Relaxed);
        self.inner.connections.lock().insert(handle, connection);
        handle
    }

    fn live(&self, handle: u64) -> Option<Arc<Connection>> {
        self.inner.connections.lock().get(&handle).cloned()
    }

    /// Connect, and hand back the handle the fragment wraps in a `Socket`.
    ///
    /// Resolution and `connect(2)` happen here, on the calling thread, for
    /// the same reason [`crate::http_server::HttpServers::listen`] binds on
    /// The calling thread: a socket exists before it is connected.
    ///
    /// Node's `connect` returns a `Socket` that is still *opening*, and
    /// that is not a detail of timing — it is what every synchronous
    /// getter on the result reports. Measured on node v24.16.0, straight
    /// after `net.connect(...)` the socket has `readyState === "opening"`,
    /// `pending === true`, and no local or remote address; all three change
    /// when the `connect` event arrives. A host that resolved and dialled on
    /// the calling thread has to answer all three questions before it can
    /// return, so it reports `open` and an address for a connection the
    /// caller has not been told about yet.
    ///
    /// The same call would also put `getaddrinfo` and the `SYN` on the
    /// engine's own thread, so a name that takes a second to resolve would
    /// stall every other extension in the process for that second. The
    /// dial therefore happens on its own thread, and this returns the
    /// handle immediately: `OPENING` and pending, no address, and the
    /// `Connected` or `Error` that settles it arriving as an event like
    /// every other.
    ///
    /// `Err` is kept for the one failure that has to be reported here: a
    /// connection with no event channel is a bug in this file rather than
    /// a thing the caller did, and there is no socket to report it on.
    pub(crate) fn connect(
        &self,
        options: &ConnectOptions,
    ) -> Result<(u64, tokio::sync::mpsc::UnboundedReceiver<NetEvent>), NetError> {
        let (command_tx, command_rx) = mpsc::channel();
        let connection = Arc::new(Connection::new(command_tx, options.allow_half_open, true));
        // The path is known before the dial, so it is recorded now: a
        // socket's own `path` is the one field node fills in before the
        // connection exists, and `Server.address()`'s pipe answer is read
        // off the same place.
        if let Some(path) = &options.path {
            *connection.path.lock() = Some(path.to_string_lossy().into_owned());
        }
        let handle = self.insert(connection.clone());
        // The channel was created with the connection, so the outbound
        // reader is just this one: there is no `attach` round trip for a
        // socket whose `Function` the `connect` call is already holding.
        // Taking it before the dial thread starts is what guarantees the
        // thread cannot fill a channel nobody owns yet — an unbounded
        // channel buffers, but a `Connected` that arrived first would then
        // be delivered before the `Socket` existed to receive it.
        let events = connection.take_inbox().ok_or_else(|| {
            NetError::new(
                "ERR_PI_NET_UNKNOWN_SOCKET",
                "connect",
                "the new socket had no event channel".to_string(),
            )
        })?;
        let thread_options = options.clone();
        std::thread::Builder::new()
            .name("pi-net-dial".to_string())
            .spawn(move || {
                run_outbound(&thread_options, connection, command_rx);
            })
            .map_err(|error| {
                NetError::new(
                    "ERR_PI_NET_CONNECT_FAILED",
                    "connect",
                    format!("could not start the net dial thread: {error}"),
                )
            })?;
        Ok((handle, events))
    }

    /// Hand an accepted connection's buffered events to a JavaScript
    /// dispatcher, and return the receiver so the caller can pump it.
    ///
    /// Only an accepted connection needs this: an outbound one gets its
    /// dispatcher from `host_net_connect`, which is already holding the
    /// `Function` by the time the `Socket` exists. An accepted connection is
    /// the other way round — the `Socket` is built *after* the `Accepted`
    /// event, in JavaScript — so the channel waits here until the socket
    /// that owns it exists.
    pub(crate) fn attach(
        &self,
        handle: u64,
    ) -> Option<tokio::sync::mpsc::UnboundedReceiver<NetEvent>> {
        self.live(handle)
            .and_then(|connection| connection.take_inbox())
    }

    /// Bind and start accepting, and hand back the id the fragment wraps in
    /// a `Server`.
    pub(crate) fn listen(
        &self,
        options: &ListenOptions,
        events: tokio::sync::mpsc::UnboundedSender<NetEvent>,
    ) -> Result<(u64, i64), NetError> {
        let listener = bind(options)?;
        let address = listener.tcp_addr();
        // `-1`, not `0`, for a pipe: that is the number node puts on a
        // `Server` that is not listening on an IP port, and an extension
        // that reads `address().port` before checking the type should get
        // the same answer here as it does there.
        let port = address.map_or(-1, |bound| i64::from(bound.port()));
        let server_id = self.inner.next_listener.fetch_add(1, Ordering::Relaxed);
        let shutdown = Arc::new(AtomicBool::new(false));
        let live = Arc::new(AtomicI64::new(0));

        let thread_shutdown = Arc::clone(&shutdown);
        let thread_live = Arc::clone(&live);
        let thread_options = options.clone();
        let registry = self.clone();
        std::thread::Builder::new()
            .name(format!("pi-net-{server_id}"))
            .spawn(move || {
                accept_loop(
                    listener,
                    &thread_options,
                    events,
                    registry,
                    thread_live,
                    thread_shutdown,
                );
            })
            .map_err(|error| {
                NetError::new(
                    "ERR_PI_NET_LISTEN_FAILED",
                    "listen",
                    format!("could not start the net listener thread: {error}"),
                )
            })?;

        self.inner.listeners.lock().insert(
            server_id,
            Arc::new(Listener {
                shutdown,
                address,
                path: options
                    .path
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
                live,
            }),
        );
        Ok((server_id, port))
    }

    /// Send a command to the thread that owns `handle`.
    ///
    /// A dead thread is not an error: node's `write` on a socket whose peer
    /// vanished is a silent no-op that eventually emits `error`, and that
    /// `error` is already queued. `false` lets the fragment skip a second
    /// failure it would be inventing.
    pub(crate) fn command(&self, handle: u64, command: Command) -> bool {
        let Some(connection) = self.live(handle) else {
            return false;
        };
        // `destroy()` reports its own result before it returns. Measured on
        // node v24.16.0: straight after `socket.destroy()`, `destroyed` is
        // `true` and `readyState` is `"closed"`, with the `close` *event*
        // still to come. So the state is written here rather than in the
        // connection thread — the thread is where the socket is torn down,
        // and the teardown is not observable until the peer has been
        // noticed, which would leave a getter answering the question with
        // the state from before the call that was supposed to change it.
        if matches!(command, Command::Destroy) {
            connection.destroyed.store(true, Ordering::Relaxed);
            connection.state.store(CLOSED, Ordering::Relaxed);
            connection.pending.store(false, Ordering::Relaxed);
        } else if matches!(command, Command::End) {
            connection.write_open.store(false, Ordering::Relaxed);
        }
        connection.commands.send(command).is_ok()
    }

    /// The synchronous half of §5.46.1's criterion 3.
    pub(crate) fn info(&self, handle: u64) -> Option<serde_json::Value> {
        let connection = self.live(handle)?;
        let mut state = connection.state.load(Ordering::Relaxed);
        let type_of_service = connection.type_of_service.load(Ordering::Relaxed);
        // `readOnly` is a refinement of `open`, not a fifth state: the
        // socket is still open, it just cannot be written to any more, and
        // an application reading `readyState` to decide whether to write
        // needs the refinement.
        if state == OPEN && !connection.write_open.load(Ordering::Relaxed) {
            state = READ_ONLY;
        }
        Some(serde_json::json!({
            "readyState": state,
            "destroyed": connection.destroyed.load(Ordering::Relaxed),
            // `connecting` is `readyState === "opening"`, not `pending`:
            // a socket that failed to resolve is not connecting and is not
            // pending either.
            "connecting": state == OPENING,
            "pending": connection.pending.load(Ordering::Relaxed),
            "bytesRead": connection.bytes_read.load(Ordering::Relaxed),
            "bytesWritten": connection.bytes_written.load(Ordering::Relaxed),
            "timeout": connection.timeout_ms.load(Ordering::Relaxed),
            "local": connection.local.lock().as_ref().map(render),
            "remote": connection.remote.lock().as_ref().map(render),
            "path": connection.path.lock().clone(),
            "typeOfService": (type_of_service >= 0).then_some(type_of_service),
        }))
    }

    /// The bound address of a listener, for `Server.address()`.
    pub(crate) fn listener_address(&self, server_id: u64) -> Option<serde_json::Value> {
        let listeners = self.inner.listeners.lock();
        let listener = listeners.get(&server_id)?;
        // A pipe's `Server.address()` is the path itself, a string rather
        // than an object — that is node's answer, and an extension that
        // branches on `typeof address()` has to see the same branch here.
        if let Some(path) = &listener.path {
            return Some(serde_json::Value::String(path.clone()));
        }
        // `render` already *is* `{address, family, port}` — the shape
        // `Server.address()` returns. Wrapping it again would give the
        // fragment `address.address.address`, which is the kind of nesting
        // that reads as a port of `undefined` three call sites later.
        Some(render(&listener.address?))
    }

    /// The number of live accepted connections, for `getConnections`.
    pub(crate) fn connection_count(&self, server_id: u64) -> Option<i64> {
        let listeners = self.inner.listeners.lock();
        let listener = listeners.get(&server_id)?;
        Some(listener.live.load(Ordering::Relaxed))
    }

    /// Stop accepting and release the port.
    pub(crate) fn close_server(&self, server_id: u64) -> Result<(), NetError> {
        let entry = self.inner.listeners.lock().remove(&server_id);
        let Some(entry) = entry else {
            return Err(NetError::new(
                "ERR_SERVER_NOT_RUNNING",
                "close",
                "Server is not running.".to_string(),
            ));
        };
        entry.shutdown.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Tear every connection and listener down.
    ///
    /// Called from [`crate::host::Inner::drop`]. A connection thread owns a
    /// real file descriptor and an accept thread owns a listening socket, so
    /// a dropped host that left either running would keep a peer waiting on
    /// a socket nobody reads.
    pub(crate) fn shutdown_all(&self) {
        let listeners: Vec<Arc<Listener>> = self.inner.listeners.lock().values().cloned().collect();
        for listener in listeners {
            listener.shutdown.store(true, Ordering::SeqCst);
        }
        self.inner.listeners.lock().clear();

        let connections: Vec<Arc<Connection>> =
            self.inner.connections.lock().values().cloned().collect();
        for connection in connections {
            let _ = connection.commands.send(Command::Destroy);
        }
        self.inner.connections.lock().clear();
    }
}

/// Node's rendering of an address.
///
/// The family string is node's, not `std`'s: node reports `"IPv4"` /
/// `"IPv6"` beside the address, and `runtime/builtins/net.rs` is where the
/// address *classification* lives — this is only the socket's own view of
/// which `SocketAddr` variant it holds, which is a different question.
fn render(address: &SocketAddr) -> serde_json::Value {
    serde_json::json!({
        "address": address.ip().to_string(),
        "family": match address {
            SocketAddr::V4(_) => "IPv4",
            SocketAddr::V6(_) => "IPv6",
        },
        "port": address.port(),
    })
}

/// A name that does not resolve, in node's shape.
///
/// `getaddrinfo` failures carry no useful `ErrorKind` — on Linux and macOS
/// they are all `Other` — so the one node reports for "no answer" is decided
/// here, with the name in the address slot. `ENOTFOUND`'s `-3008` is
/// libuv's own negative pseudo-errno, and node passes it through, so this
/// does too.
fn resolve_error(host: &str, port: u16) -> NetError {
    NetError {
        code: "ENOTFOUND".to_string(),
        errno: -3008,
        syscall: "getaddrinfo".to_string(),
        message: format!("getaddrinfo ENOTFOUND {host}"),
        address: Some(host.to_string()),
        port: Some(port),
    }
}

/// Resolve and connect, trying the resolved addresses in order.
/// The TLS client configuration, built once.
///
/// The trust store is `webpki-roots` — the same roots `reqwest` is compiled
/// with — so a `tls.connect` here trusts exactly what the host's own `fetch`
/// trusts. A second store would be a second PKI policy, and the two would
/// disagree about some certificate eventually.
fn tls_client_config(reject_unauthorized: bool) -> Arc<rustls::ClientConfig> {
    use std::sync::OnceLock;
    static VERIFIED: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    static UNVERIFIED: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    let slot = if reject_unauthorized {
        &VERIFIED
    } else {
        &UNVERIFIED
    };
    slot.get_or_init(|| {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .expect("the ring provider supports the default protocol versions");
        let config = if reject_unauthorized {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            builder.with_root_certificates(roots).with_no_client_auth()
        } else {
            // `rejectUnauthorized: false` — the caller asked for a
            // connection that does not check the certificate, which is what
            // a self-signed endpoint needs. The verifier says so in its own
            // name rather than being a silent default.
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(AcceptAnyCertificate(provider)))
                .with_no_client_auth()
        };
        Arc::new(config)
    })
    .clone()
}

/// The verifier behind `rejectUnauthorized: false`.
///
/// Every method asserts validity, which is exactly what node does when the
/// option is false — and the option is opt-in per connection, so nothing
/// reaches this verifier without having asked for it.
#[derive(Debug)]
pub(crate) struct AcceptAnyCertificate(Arc<rustls::crypto::CryptoProvider>);

impl AcceptAnyCertificate {
    /// The verifier behind `rejectUnauthorized: false`, for the two clients
    /// that honour the option — `node:tls` and `node:http2`.
    pub(crate) fn new(provider: Arc<rustls::crypto::CryptoProvider>) -> Self {
        Self(provider)
    }
}

impl rustls::client::danger::ServerCertVerifier for AcceptAnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// How long the handshake may take before the connection is refused.
///
/// The loop below polls a non-blocking socket, so without a deadline a peer
/// that accepts the TCP connection and then says nothing would park the dial
/// thread forever.
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Dial TCP and complete a TLS handshake over it.
///
/// The handshake is driven here, before the connection loop starts, rather
/// than left to the first read: `secureConnect` has to fire *because* the
/// handshake finished, and a loop that discovered a certificate error on the
/// first write would report it in the wrong place.
fn dial_tls(options: &ConnectOptions, tls: &TlsOptions) -> Result<Stream, NetError> {
    let Stream::Tcp(socket) = dial(&options.host, options.port)? else {
        return Err(NetError::new(
            "ERR_PI_NET_TLS_UNSUPPORTED",
            "connect",
            "a TLS connection needs an IP endpoint".to_string(),
        ));
    };
    let server_name =
        rustls::pki_types::ServerName::try_from(tls.servername.clone()).map_err(|_| {
            NetError::new(
                "ERR_TLS_INVALID_SERVER_NAME",
                "connect",
                format!("`{}` is not a valid server name", tls.servername),
            )
        })?;
    let connection =
        rustls::ClientConnection::new(tls_client_config(tls.reject_unauthorized), server_name)
            .map_err(|error| {
                NetError::new(
                    "ERR_PI_NET_TLS_HANDSHAKE",
                    "connect",
                    format!("the TLS session could not be created: {error}"),
                )
            })?;
    let mut stream = rustls::StreamOwned::new(connection, socket);
    let deadline = std::time::Instant::now() + TLS_HANDSHAKE_TIMEOUT;
    while stream.conn.is_handshaking() {
        match stream.conn.complete_io(&mut stream.sock) {
            Ok(_) => {}
            // The socket is non-blocking, so "nothing yet" is the normal
            // case rather than an error. The sleep is what keeps this from
            // being a busy loop; 1 ms is far below the round trip it waits
            // for and far above the cost of waking.
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= deadline {
                    return Err(NetError::new(
                        "ERR_PI_NET_TLS_HANDSHAKE",
                        "connect",
                        "the TLS handshake did not complete in time".to_string(),
                    ));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(error) => {
                return Err(NetError::new(
                    "ERR_PI_NET_TLS_HANDSHAKE",
                    "connect",
                    format!("the TLS handshake failed: {error}"),
                ))
            }
        }
    }
    Ok(Stream::Tls(Box::new(std::sync::Mutex::new(stream))))
}

fn dial(host: &str, port: u16) -> Result<Stream, NetError> {
    // `ToSocketAddrs` is `getaddrinfo`, so this is the system resolver and
    // the system `/etc/hosts` — there is no second DNS implementation to
    // write, and none to disagree with.
    let addresses: Vec<SocketAddr> = match (host, port).to_socket_addrs() {
        Ok(iter) => iter.collect(),
        Err(_) => return Err(resolve_error(host, port)),
    };
    if addresses.is_empty() {
        return Err(resolve_error(host, port));
    }
    let mut last: Option<std::io::Error> = None;
    for address in &addresses {
        match TcpStream::connect(address) {
            Ok(stream) => return Ok(Stream::Tcp(stream)),
            // Node's Happy Eyeballs *races* the families rather than
            // trying them in order, so a host whose first address is
            // unreachable and whose second answers succeeds there and takes
            // `options.timeout` here. The connection still happens, and the
            // address is the one the caller asked for — which is the
            // property an extension depends on.
            Err(error) => last = Some(error),
        }
    }
    // The message names the *host the caller wrote*, not the resolved
    // address: `connect ECONNREFUSED 127.0.0.1:1` for `connect(1,
    // "127.0.0.1")`, and `connect ECONNREFUSED example.invalid:1` when the
    // name is what failed. An extension matching on the string sees the
    // same text node prints.
    Err(NetError::from_io(
        &last.unwrap_or_else(|| std::io::Error::other("connect failed")),
        "connect",
        host,
        port,
    ))
}

/// Connect to a pipe. Node's path form has no port and no host, so a
/// failure names the path in the address slot and reports the syscall
/// `connect` the same way an IP refusal does.
#[cfg(unix)]
fn dial_pipe(path: &std::path::Path) -> Result<Stream, NetError> {
    UnixStream::connect(path)
        .map(Stream::Unix)
        .map_err(|error| NetError::from_io_pipe(&error, "connect", path))
}

/// Connect to a pipe on a platform without the AF_UNIX family.
///
/// Windows has named pipes (`\\.\pipe\name`), which are a different
/// object with a different lifetime and a different addressing rule, and
/// node's Windows build routes the `path` form to them. This port does
/// not implement named pipes, so the call is refused with `ENOTSUP`
/// rather than answered with a socket that is not what was asked for.
#[cfg(not(unix))]
fn dial_pipe(path: &std::path::Path) -> Result<Stream, NetError> {
    Err(pipe_unsupported("connect", path))
}

/// A pipe the platform cannot provide.
///
/// `ENOTSUP` is the honest answer: the platform has no AF_UNIX family, so
/// the operation is not supported rather than failed.
#[cfg(not(unix))]
fn pipe_unsupported(syscall: &str, path: &std::path::Path) -> NetError {
    NetError::new(
        "ENOTSUP",
        syscall,
        format!(
            "{syscall} ENOTSUP: unix domain sockets are not available on this platform {}",
            path.display()
        ),
    )
}

/// Bind a pipe. A `path` that already holds a socket is `EADDRINUSE`, which
/// is what the kernel says and what node passes through — the `unlink`
/// first would make the same call succeed the second time, which is a
/// different behaviour from the one an extension can observe on node.
///
/// The syscall is `listen` rather than `bind`, which is the one place the
/// two families genuinely disagree and node is not the one generalising
/// from the TCP case. Measured on node v24.16.0, `listen("/taken")` reports
/// `syscall === "listen"` while `listen(0, "127.0.0.1")` on a taken port
/// reports `syscall === "bind"`. Both messages still end in the address, so
/// a handler that matches on `code` is unaffected and one that matches on
/// `syscall` has to match on both.
#[cfg(unix)]
fn bind_pipe(path: &std::path::Path) -> Result<Bound, NetError> {
    UnixListener::bind(path)
        .map(Bound::Unix)
        .map_err(|error| NetError::from_io_pipe(&error, "listen", path))
}

/// Bind a pipe on a platform without the AF_UNIX family. See
/// [`dial_pipe`] for why the answer is `ENOTSUP`.
#[cfg(not(unix))]
fn bind_pipe(path: &std::path::Path) -> Result<Bound, NetError> {
    Err(pipe_unsupported("listen", path))
}

/// Bind a listener, trying the families in the order node does.
fn bind(options: &ListenOptions) -> Result<Bound, NetError> {
    if let Some(path) = &options.path {
        return bind_pipe(path);
    }
    let candidates: Vec<String> = if options.ipv6_only {
        vec![ipv6_literal(&options.host)]
    } else if options.host.is_empty() || options.host == "::" {
        // Node's default when no host is given is `::` where IPv6 is
        // available and `0.0.0.0` otherwise, and a dual-stack `::` is what
        // an extension that does not care about the family gets. Binding
        // `0.0.0.0` here instead would silently refuse IPv6 peers.
        vec!["[::]".to_string(), "0.0.0.0".to_string()]
    } else if options.host.contains(':') {
        vec![ipv6_literal(&options.host)]
    } else {
        vec![options.host.clone()]
    };

    let mut last: Option<std::io::Error> = None;
    for candidate in &candidates {
        match TcpListener::bind((candidate.as_str(), options.port)) {
            Ok(listener) => return Ok(Bound::Tcp(listener)),
            Err(error) => last = Some(error),
        }
    }
    Err(NetError::from_io(
        &last.unwrap_or_else(|| std::io::Error::other("bind failed")),
        "bind",
        &options.host,
        options.port,
    ))
}

/// `TcpListener::bind` wants a bare address, and a bracketed one only
/// parses for the v6 family, so a bare `::1` has to keep its brackets and
/// `*` — which is what `listen("*")` means — has to become `::`.
fn ipv6_literal(host: &str) -> String {
    if host.starts_with('[') {
        host.to_string()
    } else if host == "*" {
        "[::]".to_string()
    } else {
        format!("[{host}]")
    }
}

/// Apply the socket options node exposes, in the order a `connect` would.
fn apply_socket_options(
    stream: &Stream,
    no_delay: Option<bool>,
    keep_alive: Option<(bool, u64)>,
    type_of_service: i64,
) -> Result<(), NetError> {
    if let Some(no_delay) = no_delay {
        stream
            .set_nodelay(no_delay)
            .map_err(|error| NetError::from_io(&error, "setsockopt", "", 0))?;
    }
    if let Some((enabled, delay)) = keep_alive {
        apply_keep_alive(stream, enabled, delay)?;
    }
    if type_of_service >= 0 {
        apply_type_of_service(stream, type_of_service as u32);
    }
    Ok(())
}

/// `setKeepAlive`, including the initial-delay half.
///
/// `std::net::TcpStream` has **no** keepalive method at all — not the
/// boolean, not the delay — so this is `socket2` for both halves, and the
/// delay is the reason the dependency exists rather than a nicety: it is
/// the difference between "the kernel probes every 75 seconds" and "every
/// 50 milliseconds", which a server with short-lived clients sees as a
/// two-minute hang.
///
/// The `false` case stays a separate call because `SO_KEEPALIVE` is a
/// *value* option: turning keepalive off is `setsockopt(SO_KEEPALIVE, 0)`,
/// not the absence of a keepalive struct.
fn apply_keep_alive(stream: &Stream, enabled: bool, delay_ms: u64) -> Result<(), NetError> {
    // `SockRef` is the one place both families meet, and it is the reason
    // `socket2` keeps its value here: `SO_KEEPALIVE` and `IP_TOS` are
    // `setsockopt(2)` calls that work on a pipe's descriptor too, and node
    // sets them on one, so the honest answer is to set them and let the
    // kernel say no.
    // The guard is bound outside the match so the `SockRef` it borrows from
    // outlives it; a temporary inside the arm would be dropped at the end of
    // the arm.
    let tls_guard;
    let socket = match stream {
        Stream::Tcp(stream) => SockRef::from(stream),
        #[cfg(unix)]
        Stream::Unix(stream) => SockRef::from(stream),
        // The options belong to the transport, so a TLS socket sets them on
        // the socket underneath — which is where the kernel would apply them
        // anyway.
        Stream::Tls(stream) => {
            tls_guard = stream.lock().expect("tls stream lock");
            SockRef::from(&tls_guard.sock)
        }
    };
    if !enabled {
        return socket
            .set_keepalive(false)
            .map_err(|error| NetError::from_io(&error, "setsockopt", "", 0));
    }
    let mut keepalive = TcpKeepalive::new();
    if delay_ms > 0 {
        keepalive = keepalive.with_time(Duration::from_millis(delay_ms));
    }
    socket
        .set_tcp_keepalive(&keepalive)
        .map_err(|error| NetError::from_io(&error, "setsockopt", "", 0))
}

/// `setTypeOfService`, the third option `std` does not expose.
fn apply_type_of_service(stream: &Stream, value: u32) {
    let tls_guard;
    let socket = match stream {
        Stream::Tcp(stream) => SockRef::from(stream),
        #[cfg(unix)]
        Stream::Unix(stream) => SockRef::from(stream),
        Stream::Tls(stream) => {
            tls_guard = stream.lock().expect("tls stream lock");
            SockRef::from(&tls_guard.sock)
        }
    };
    let _ = socket.set_tos_v4(value);
}

/// Start the thread that owns one connection.
///
/// `announce` is what separates the two kinds of connection without a
/// second type: an outbound one emits `Connected`, an accepted one does
/// not, because node emits no `connect` for a socket its own server handed
/// it.
fn spawn_connection(
    stream: Stream,
    connection: Arc<Connection>,
    commands: Receiver<Command>,
    announce: bool,
) {
    std::thread::Builder::new()
        .name(format!(
            "pi-net-conn-{:?}",
            connection.remote.lock().map(|a| a.port())
        ))
        .spawn(move || {
            // The read timeout is what turns `std`'s lack of `select` into
            // a loop that can still answer a `destroy()`. Without it a
            // `Command::Destroy` would wait for the peer's next byte, which
            // is exactly the hang §5.46.1's criterion 4 rules out.
            let _ = stream.set_read_timeout(Some(READ_TICK));
            run_connection(stream, connection, commands, announce);
        })
        .ok();
}

/// The accept thread's body.
fn accept_loop(
    listener: Bound,
    options: &ListenOptions,
    events: tokio::sync::mpsc::UnboundedSender<NetEvent>,
    registry: TcpRegistry,
    live: Arc<AtomicI64>,
    shutdown: Arc<AtomicBool>,
) {
    // A non-blocking accept is what lets the loop notice `close()`: the
    // blocking `accept` parks in the kernel with no timeout, and a server
    // that has to be closable from a JavaScript call cannot wait for a
    // peer.
    if listener.set_nonblocking(true).is_err() {
        let _ = events.send(NetEvent::ServerClosed);
        return;
    }
    loop {
        if shutdown.load(Ordering::SeqCst) {
            let _ = events.send(NetEvent::ServerClosed);
            return;
        }
        match listener.accept() {
            Ok((stream, peer)) => {
                let (local, _) = stream.endpoints();
                if apply_socket_options(&stream, options.no_delay, options.keep_alive, -1).is_err()
                {
                    continue;
                }
                let (command_tx, command_rx) = mpsc::channel();
                // The receiving half stays parked inside the connection
                // until `host_net_attach` claims it, and an unbounded
                // channel nobody is draining still buffers. That is what
                // lets a peer that writes and immediately closes deliver
                // its bytes to a `Socket` JavaScript has not built yet.
                let connection =
                    Arc::new(Connection::new(command_tx, options.allow_half_open, false));
                connection.state.store(OPEN, Ordering::Relaxed);
                *connection.local.lock() = local;
                *connection.remote.lock() = peer;
                let path = options
                    .path
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned());
                if let Some(path) = &path {
                    *connection.path.lock() = Some(path.clone());
                }
                let handle = registry.insert(connection.clone());
                // Registered before the increment rather than after: the
                // connection thread starts below, and it can reach
                // `leave_listener_count` before this function has finished
                // the line after this one on another core.
                *connection.listener_live.lock() = Some(Arc::clone(&live));
                live.fetch_add(1, Ordering::Relaxed);
                let _ = events.send(NetEvent::Accepted {
                    handle,
                    local,
                    remote: peer,
                    path,
                });
                spawn_connection(stream, connection, command_rx, /* announce */ false);
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(READ_TICK);
            }
            Err(_) => {
                let _ = events.send(NetEvent::ServerClosed);
                return;
            }
        }
    }
}

/// The dial half of an outbound connection: resolve, connect, and either
/// hand the socket to [`run_connection`] or report the refusal.
///
/// Every outcome is an event rather than a return value, because the
/// caller has already been given the handle: node's `connect` answers a
/// refusal with an `error` event followed by a `close`, and a value this
/// function could return would have nowhere to go.
fn run_outbound(
    options: &ConnectOptions,
    connection: Arc<Connection>,
    commands: Receiver<Command>,
) {
    let dialed = match (&options.path, &options.tls) {
        (Some(path), _) => dial_pipe(path),
        (None, Some(tls)) => dial_tls(options, tls),
        (None, None) => dial(&options.host, options.port),
    };
    let stream = match dialed {
        Ok(stream) => stream,
        Err(error) => {
            fail_outbound(&connection, error);
            return;
        }
    };
    // The socket options are part of the connect, and a failure to apply
    // one is a failure to connect as far as the caller is concerned --
    // `setNoDelay` on a closed socket reports `EPERM` from `connect` too.
    if let Err(error) = apply_socket_options(
        &stream,
        options.no_delay,
        options.keep_alive,
        connection.type_of_service.load(Ordering::Relaxed),
    ) {
        fail_outbound(&connection, error);
        return;
    }

    let (local, remote) = stream.endpoints();
    *connection.local.lock() = local;
    *connection.remote.lock() = remote;
    // `open` and no longer pending, in that order, because `pending` is
    // what an extension checks to decide whether to wait: a socket that
    // reported `open` while still pending would let a `write` run before
    // there was anything to write to.
    connection.state.store(OPEN, Ordering::Relaxed);
    connection.pending.store(false, Ordering::Relaxed);
    // The same read timeout `spawn_connection` sets, applied here because
    // this path does not go through it: without it the loop below parks in
    // `read` and a `destroy()` that arrived during the dial waits for the
    // peer's next byte.
    let _ = stream.set_read_timeout(Some(READ_TICK));
    run_connection(stream, connection, commands, /* announce */ true);
}

/// Report a dial that never became a connection.
///
/// The three pieces of state are written before either event, for the same
/// reason the events are in this order: a `close` handler that reads
/// `readyState` or `destroyed` has to find the socket already closed, and
/// node's answer is that it is — measured on node v24.16.0, a refused
/// connection leaves `destroyed === true` and `readyState === "closed"`.
/// `had_error` is `true` unconditionally because the only way to get here
/// is the failure being reported, and that is the argument node passes to
/// its own `close`.
fn fail_outbound(connection: &Arc<Connection>, error: NetError) {
    connection.pending.store(false, Ordering::Relaxed);
    connection.destroyed.store(true, Ordering::Relaxed);
    connection.state.store(CLOSED, Ordering::Relaxed);
    connection.send(NetEvent::Error(error));
    connection.send(NetEvent::Close { had_error: true });
}

/// The read/command loop for one connection.
fn run_connection(
    stream: Stream,
    connection: Arc<Connection>,
    commands: Receiver<Command>,
    announce: bool,
) {
    let mut buffer = vec![0u8; READ_CHUNK];
    let mut had_error = false;
    let mut write_open = true;
    let mut read_open = true;
    let mut deadline: Option<Instant> = None;

    if announce {
        // Announced even for a pipe, where both ends are `None`: node emits
        // `connect` for a pipe connection too, and a socket that reported
        // `connecting` forever because it had no IP address would be a
        // second opinion about an event node does emit.
        connection.send(NetEvent::Connected {
            local: *connection.local.lock(),
            remote: *connection.remote.lock(),
            path: connection.path.lock().clone(),
        });
    }

    while read_open || write_open {
        // Commands first: a `destroy()` that arrives while the peer is
        // silent has to take effect before the next read parks.
        let mut finished = false;
        loop {
            match commands.try_recv() {
                Ok(command) => {
                    match apply_command(&stream, &connection, command, &mut write_open) {
                        Step::Continue => {}
                        Step::Deadline(Some(duration)) => {
                            deadline = Some(Instant::now() + duration)
                        }
                        Step::Deadline(None) => deadline = None,
                        Step::Finished => finished = true,
                    }
                }
                Err(TryRecvError::Empty) => break,
                // The fragment dropped its side, so the connection is over
                // for the same reason it is over when a peer vanishes.
                Err(TryRecvError::Disconnected) => finished = true,
            }
        }
        if finished || connection.destroyed.load(Ordering::Relaxed) {
            break;
        }

        if read_open && !connection.paused.load(Ordering::Relaxed) {
            match stream.read(&mut buffer) {
                Ok(0) => {
                    read_open = false;
                    connection.send(NetEvent::End);
                    if !connection.allow_half_open.load(Ordering::Relaxed) {
                        write_open = false;
                    }
                    let _ = stream.shutdown_write();
                }
                Ok(count) => {
                    connection
                        .bytes_read
                        .fetch_add(count as u64, Ordering::Relaxed);
                    if !connection.send(NetEvent::Data(buffer[..count].to_vec())) {
                        read_open = false;
                        write_open = false;
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) => {}
                Err(error) => {
                    had_error = true;
                    connection.send(NetEvent::Error(read_error(&error, &connection)));
                    read_open = false;
                    write_open = false;
                }
            }
        } else {
            // Either the read half is done, or a `pause()` is in effect and
            // the kernel buffer is what is applying backpressure. Both park
            // on the tick so a queued `Resume` or `Destroy` is still seen.
            std::thread::sleep(READ_TICK);
        }

        // The idle timer is node's `setTimeout`, and node does not touch
        // the socket on its own: it emits `timeout` and leaves the destroy
        // to the application unless the application registered no listener.
        // So this only reports, and the fragment decides.
        if let Some(at) = deadline {
            if Instant::now() >= at {
                deadline = None;
                if !connection.send(NetEvent::Timeout) {
                    break;
                }
            }
        }
    }

    connection.state.store(CLOSED, Ordering::Relaxed);
    connection.destroyed.store(true, Ordering::Relaxed);
    connection.pending.store(false, Ordering::Relaxed);
    // Before the event, because a `getConnections` an application runs in
    // its own `close` handler has to see the connection already gone. The
    // counter a listener keeps is a count of open connections, and an open
    // one is the one that has not reported its close.
    connection.leave_listener_count();
    connection.send(NetEvent::Close { had_error });
}

/// A read failure, addressed the way node addresses one.
fn read_error(error: &std::io::Error, connection: &Arc<Connection>) -> NetError {
    let (address, port) = connection
        .remote
        .lock()
        .map(|a| (a.ip().to_string(), a.port()))
        .unwrap_or_default();
    NetError::from_io(error, "read", &address, port)
}

/// What applying one command did to the loop's own state.
///
/// A `bool` would be the obvious return type and it cannot carry the answer:
/// `setTimeout` moves the deadline, `destroy` ends the connection, and
/// `write("")` does neither — and the caller has to tell those three apart
/// or it re-arms a timer it should have dropped. An enum says which.
enum Step {
    /// Nothing about the loop changed.
    Continue,
    /// The idle timer moved. `None` is "disarmed", which is what
    /// `setTimeout(0)` does and is not the same as "unchanged".
    Deadline(Option<Duration>),
    /// The connection is over.
    Finished,
}

/// Apply one command.
fn apply_command(
    stream: &Stream,
    connection: &Arc<Connection>,
    command: Command,
    write_open: &mut bool,
) -> Step {
    match command {
        Command::Write(bytes) => {
            if bytes.is_empty() {
                // `write("")` is a successful no-op in node, and it is the
                // one case where a zero-length write must not become a
                // shutdown.
                return Step::Continue;
            }
            match stream.write_all(&bytes) {
                Ok(()) => {
                    connection
                        .bytes_written
                        .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                    Step::Continue
                }
                Err(error) if error.kind() == ErrorKind::BrokenPipe => {
                    // A peer that closed early is the normal outcome of
                    // `end()` racing a write, and node reports it as
                    // `close` with no `error` when nothing was pending.
                    *write_open = false;
                    Step::Continue
                }
                Err(error) => {
                    connection.send(NetEvent::Error(read_error(&error, connection)));
                    *write_open = false;
                    Step::Finished
                }
            }
        }
        Command::End => {
            if *write_open {
                let _ = stream.shutdown_write();
                *write_open = false;
            }
            Step::Continue
        }
        Command::Pause => {
            connection.paused.store(true, Ordering::Relaxed);
            Step::Continue
        }
        Command::Resume => {
            connection.paused.store(false, Ordering::Relaxed);
            Step::Continue
        }
        Command::SetNoDelay(on) => {
            let _ = stream.set_nodelay(on);
            Step::Continue
        }
        Command::SetKeepAlive(enabled, delay) => {
            let _ = apply_keep_alive(stream, enabled, delay);
            Step::Continue
        }
        Command::SetTypeOfService(value) => {
            connection
                .type_of_service
                .store(value as i64, Ordering::Relaxed);
            apply_type_of_service(stream, value as u32);
            Step::Continue
        }
        Command::SetTimeout(milliseconds) => {
            connection
                .timeout_ms
                .store(milliseconds as i64, Ordering::Relaxed);
            if milliseconds == 0 {
                // Node's `setTimeout(0)` disarms rather than arming a timer
                // that fires immediately, and the getter reads back `0`.
                Step::Deadline(None)
            } else {
                Step::Deadline(Some(Duration::from_millis(milliseconds)))
            }
        }
        Command::Destroy => {
            connection.destroyed.store(true, Ordering::Relaxed);
            let _ = stream.shutdown_both();
            Step::Finished
        }
    }
}

// ---------------------------------------------------------------------------
// The bridge
//
// Four functions, and the reason there are four rather than one is that
// they answer four different questions. `parse_*_options` turns the
// fragment's JSON into a typed request; `socket_command` turns one op name
// and one payload into one `Command`; `event_to_json` is the only place
// that knows what a `NetEvent` looks like on the wire. Everything above
// this line is transport, and everything below it is the shape the
// fragment agreed on.
// ---------------------------------------------------------------------------

/// The `host_net_connect` payload, as a typed request.
///
/// Deserializing into a `#[derive(Deserialize)]` struct would be the
/// shorter spelling, and it is the wrong one: a field the fragment sends
/// as `null` and a field it omits are the same case here, but a *wrong*
/// type would be a serde error string rather than a node one, and the
/// fragment has already validated every field against node's rules before
/// it gets this far. This is the last mile, so it takes what it is given.
pub(crate) fn parse_connect_options(value: &serde_json::Value) -> ConnectOptions {
    ConnectOptions {
        path: value
            .get("path")
            .and_then(serde_json::Value::as_str)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from),
        host: value
            .get("host")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("localhost")
            .to_string(),
        port: value
            .get("port")
            .and_then(serde_json::Value::as_u64)
            .and_then(|port| u16::try_from(port).ok())
            .unwrap_or(0),
        allow_half_open: value
            .get("allowHalfOpen")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        no_delay: value.get("noDelay").and_then(serde_json::Value::as_bool),
        keep_alive: parse_keep_alive(value.get("keepAlive")),
        tls: value.get("tls").and_then(|tls| {
            let servername = tls.get("servername").and_then(serde_json::Value::as_str)?;
            Some(TlsOptions {
                servername: servername.to_string(),
                reject_unauthorized: tls
                    .get("rejectUnauthorized")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(true),
            })
        }),
    }
}

/// The `host_net_listen` payload, as a typed request.
pub(crate) fn parse_listen_options(value: &serde_json::Value) -> ListenOptions {
    ListenOptions {
        path: value
            .get("path")
            .and_then(serde_json::Value::as_str)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from),
        host: value
            .get("host")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string(),
        port: value
            .get("port")
            .and_then(serde_json::Value::as_u64)
            .and_then(|port| u16::try_from(port).ok())
            .unwrap_or(0),
        allow_half_open: value
            .get("allowHalfOpen")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        no_delay: value.get("noDelay").and_then(serde_json::Value::as_bool),
        keep_alive: parse_keep_alive(value.get("keepAlive")),
        ipv6_only: value
            .get("ipv6Only")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
    }
}

/// `[enabled, delayMs]`, or `None` for "the caller did not ask".
fn parse_keep_alive(value: Option<&serde_json::Value>) -> Option<(bool, u64)> {
    let pair = value?.as_array()?;
    Some((
        pair.first()
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        pair.get(1).and_then(serde_json::Value::as_u64).unwrap_or(0),
    ))
}

/// One `host_net_socket` op, as a [`Command`].
///
/// The `arg` is base64 for `write` and text for everything else, which is
/// not a uniform encoding but is the minimum: a `write` payload is bytes
/// that JSON cannot carry, and every other payload is an option value that
/// is *more* readable as text than as a one-element array.
pub(crate) fn socket_command(
    registry: &TcpRegistry,
    handle: u64,
    op: &str,
    arg: &str,
) -> Result<(), NetError> {
    let command = match op {
        "write" => {
            let bytes = base64_decode(arg)?;
            Command::Write(bytes)
        }
        "end" => Command::End,
        "pause" => Command::Pause,
        "resume" => Command::Resume,
        "setNoDelay" => Command::SetNoDelay(arg != "false"),
        "setKeepAlive" => {
            let decoded: Vec<serde_json::Value> = serde_json::from_str(arg).map_err(|error| {
                NetError::new(
                    "ERR_PI_NET_BAD_ARGUMENT",
                    "setsockopt",
                    format!("the host could not read the keep-alive setting: {error}"),
                )
            })?;
            Command::SetKeepAlive(
                decoded
                    .first()
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
                decoded
                    .get(1)
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
            )
        }
        "setTypeOfService" => Command::SetTypeOfService(arg.parse::<i32>().map_err(|error| {
            NetError::new(
                "ERR_PI_NET_BAD_ARGUMENT",
                "setsockopt",
                format!("the host could not read the type-of-service value: {error}"),
            )
        })?),
        "setTimeout" => Command::SetTimeout(arg.parse::<u64>().map_err(|error| {
            NetError::new(
                "ERR_PI_NET_BAD_ARGUMENT",
                "setsockopt",
                format!("the host could not read the timeout: {error}"),
            )
        })?),
        "destroy" => Command::Destroy,
        other => {
            return Err(NetError::new(
                "ERR_PI_NET_UNKNOWN_OP",
                "socket",
                format!("the host does not implement a net socket op named `{other}`"),
            ));
        }
    };
    if registry.command(handle, command) {
        Ok(())
    } else {
        // A dead thread is not a failure here. Node's `write` on a socket
        // whose peer vanished is a no-op whose `error` has already been
        // delivered, and a `destroy` on a socket that is already gone is
        // idempotent. Reporting either would invent a second error for one
        // cause.
        Ok(())
    }
}

/// `base64` in, bytes out.
///
/// The decode half of the same `base64` crate the `WebSocket` global and
/// `node:http` already use for their bodies, so a socket's bytes cross the
/// bridge in the same encoding as every other byte payload in this host
/// and there is one decoder rather than three.
fn base64_decode(arg: &str) -> Result<Vec<u8>, NetError> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(arg)
        .map_err(|error| {
            NetError::new(
                "ERR_PI_NET_BAD_ARGUMENT",
                "write",
                format!("the host could not read the write payload: {error}"),
            )
        })
}

/// One `NetEvent`, as the JSON the fragment's dispatcher switches on.
///
/// `base64` for the payload, for the same reason `node:http` uses it for a
/// request body: bytes are the one thing JSON cannot carry, and a
/// `Vec<u8>` hand-rolled into a string would be a second encoding nobody
/// else in this host uses.
pub(crate) fn event_to_json(event: &NetEvent) -> String {
    use base64::Engine as _;
    let payload = match event {
        NetEvent::Connected {
            local,
            remote,
            path,
        } => serde_json::json!({
            "t": "connected",
            "local": local.as_ref().map(render),
            "remote": remote.as_ref().map(render),
            "path": path,
        }),
        NetEvent::Data(bytes) => serde_json::json!({
            "t": "data",
            "base64": base64::engine::general_purpose::STANDARD.encode(bytes),
        }),
        NetEvent::End => serde_json::json!({ "t": "end" }),
        NetEvent::Timeout => serde_json::json!({ "t": "timeout" }),
        NetEvent::Close { had_error } => {
            serde_json::json!({ "t": "close", "hadError": had_error })
        }
        NetEvent::Error(error) => serde_json::json!({
            "t": "error",
            "code": error.code,
            "message": error.message,
            "errno": error.errno,
            "syscall": error.syscall,
            "address": error.address,
            "port": error.port,
        }),
        NetEvent::Accepted {
            handle,
            local,
            remote,
            path,
        } => serde_json::json!({
            "t": "accepted",
            "handle": handle,
            "local": local.as_ref().map(render),
            "remote": remote.as_ref().map(render),
            "path": path,
        }),
        NetEvent::ServerClosed => serde_json::json!({ "t": "closed" }),
    };
    payload.to_string()
}
