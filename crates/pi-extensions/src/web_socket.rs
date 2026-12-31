//! The `WebSocket` transport: RFC 6455 framing, plus the little state
//! machine the JS global exposes.
//!
//! # What is Rust's and what is JS's
//!
//! The split is the one [`crate::web_binary`] draws, for a different
//! reason. A `WebSocket` is not a value with contents to protect; it is a
//! *connection*, and a connection has a thread, a socket and a handshake
//! behind it. None of that can live in a JS object, and all of it is
//! already implemented — RFC 6455's masking, fragmentation, control
//! frames and close handshake are `tungstenite`'s, and this module is the
//! part that has to exist anyway: an event queue a JS `await` can drain,
//! the `readyState` counter, and the `bufferedAmount` accounting.
//!
//! What stays in the prelude is the part that is only observable as a
//! live JS value: the `EventTarget` identity (a `WebSocket` must be an
//! `EventTarget`, and node's is), `onopen`/`onmessage`/`onclose`/
//! `onerror` as accessor pairs that share storage with
//! `addEventListener`, `binaryType` deciding whether a binary frame
//! arrives as a `Blob` or an `ArrayBuffer`, and the DOMException the
//! *constructor* throws before any socket exists.
//!
//! # Why the events are polled and not pushed
//!
//! The host is a single-threaded engine: Rust cannot call a JS callback
//! from the socket thread without re-entering the runtime mid-await, and
//! `rquickjs`'s async support is the only place a promise can be driven
//! from. So the socket thread owns the `tungstenite` socket and pushes
//! `Event` records into an unbounded channel; the prelude runs one
//! `await host_ws_next(handle)` loop per socket and dispatches what comes
//! back. That is the same shape `host_fetch` has — the network is driven
//! from a task, and the JS side owns the ordering — with the difference
//! that a socket outlives one call.
//!
//! # Threads
//!
//! One OS thread per open socket, running the *blocking* `tungstenite`
//! client with a short read timeout so it can also drain its outbound
//! command queue. The alternative — `tokio-tungstenite` in a task on the
//! host runtime — would need a second runtime or would put a blocking
//! handshake on the same thread that drives every extension's promises.
//! A thread that nothing else multiplexes with is the cheaper mistake.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use parking_lot::Mutex as ParkingMutex;
use serde_json::{json, Value};
use tokio::sync::mpsc as tokio_mpsc;
use tokio::sync::Mutex as TokioMutex;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Error as WsError, Message};

/// How long the socket thread waits for a frame before looking at its
/// outbound queue again.
///
/// This is a latency floor on `send()` during an idle read, and the
/// reason it is 5ms rather than 50: `send` is the one call an extension
/// makes in a hot loop, and a 50ms floor would put 50ms between two
/// echoed messages. 200 wakeups/s per socket is the price, and a socket
/// that is being read from constantly never pays it.
const READ_POLL: Duration = Duration::from_millis(5);

/// How long to keep reading after `close()` was sent, waiting for the
/// peer's close frame. RFC 6455 gives the peer no deadline; node's
/// `close()` resolves its `onclose` with `wasClean: false` when the
/// socket drops without one, so a bounded wait is what makes that
/// distinction observable rather than a hang.
const CLOSE_GRACE: Duration = Duration::from_secs(5);

/// One WebSocket, as Rust sees it.
#[derive(Debug)]
struct Socket {
    /// Outbound commands. Unbounded, because a `send()` from JS must not
    /// block the engine, and the thread drains it on every poll.
    commands: Sender<Command>,
    /// Inbound events, owned by whichever `host_ws_next` is awaiting.
    events: TokioMutex<tokio_mpsc::UnboundedReceiver<Event>>,
    /// 0 connecting, 1 open, 2 closing, 3 closed. The same numbers the
    /// `WebSocket` constants use, because `readyState` is the only reader.
    state: AtomicU8,
    /// Bytes handed to `send()` that the thread has not written yet.
    buffered: AtomicU64,
    /// The negotiated subprotocol and extensions, empty until open.
    negotiated: ParkingMutex<(String, String)>,
}

/// What the socket thread is asked to do from JS.
#[derive(Debug)]
enum Command {
    /// A text frame.
    Text(String),
    /// A binary frame, already base64-decoded by the caller.
    Binary(Vec<u8>),
    /// Start the close handshake. `None` is a close frame with *no* status
    /// code, which is what `close()` with no arguments sends: node writes
    /// an empty close body rather than inventing 1000.
    Close(Option<u16>, String),
    /// Drop the connection without a handshake. What a released JS
    /// object asks for: node aborts rather than closes when the
    /// `WebSocket` is collected.
    Abort,
}

/// What the socket thread reports back to JS.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    Open {
        protocol: String,
        extensions: String,
    },
    Text(String),
    Binary(Vec<u8>),
    Close {
        code: u16,
        reason: String,
        was_clean: bool,
    },
    /// A transport-level failure, or the `error` node fires before a
    /// `close` that no close frame preceded. Its string is the transport
    /// detail; node's own `error` event carries an empty `message` and
    /// puts what it has on the event's inner `TypeError`, which is where
    /// the prelude puts this too.
    Error(String),
}

impl Event {
    fn to_json(&self) -> Value {
        match self {
            Self::Open {
                protocol,
                extensions,
            } => json!({
                "kind": "open",
                "protocol": protocol,
                "extensions": extensions,
            }),
            Self::Text(text) => json!({ "kind": "message", "binary": false, "text": text }),
            Self::Binary(bytes) => json!({
                "kind": "message",
                "binary": true,
                "base64": BASE64.encode(bytes),
            }),
            Self::Close {
                code,
                reason,
                was_clean,
            } => json!({
                "kind": "close",
                "code": code,
                "reason": reason,
                "wasClean": was_clean,
            }),
            Self::Error(message) => json!({ "kind": "error", "message": message }),
        }
    }
}

/// Why a `WebSocket` call was refused.
///
/// The three names are the three `DOMException`s node raises before any
/// network work happens, and `code` is the legacy code the HTML table
/// gives each one — the prelude rebuilds the `DOMException` from the
/// pair, so a `name` without its numeric code would be a different
/// observation than node's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SocketError {
    /// The URL could not be parsed, or names a scheme that is not `ws` /
    /// `wss` / `http` / `https`, or carries a fragment.
    BadUrl(String),
    /// A subprotocol was empty, not a token, or repeated.
    BadProtocol,
    /// The URL names a scheme that is not `ws` / `wss` / `http` / `https`.
    Scheme,
    /// `send()` while the connection is not open.
    NotOpen,
    /// `close()` with a code outside `1000` and `3000..=4999`.
    BadCloseCode,
    /// `close()` with a reason of 123 bytes or more.
    BadCloseReason(usize),
    /// The op named a handle this store does not have.
    UnknownHandle(u64),
}

impl SocketError {
    /// The `DOMException` name node uses.
    fn name(&self) -> &'static str {
        match self {
            Self::BadUrl(_) | Self::BadProtocol | Self::BadCloseReason(_) | Self::Scheme => {
                "SyntaxError"
            }
            Self::NotOpen => "InvalidStateError",
            Self::BadCloseCode => "InvalidAccessError",
            // Not reachable from a well-behaved prelude: the handle comes
            // from this store. `InvalidStateError` is the closest of the
            // three and the message says what actually happened.
            Self::UnknownHandle(_) => "InvalidStateError",
        }
    }

    /// The legacy `DOMException` code: 12 `SyntaxError`, 11
    /// `InvalidStateError`, 15 `InvalidAccessError`.
    fn code(&self) -> u32 {
        match self {
            Self::BadUrl(_) | Self::BadProtocol | Self::BadCloseReason(_) | Self::Scheme => 12,
            Self::BadCloseCode => 15,
            _ => 11,
        }
    }

    /// Node's message, measured on v24.16.0.
    fn message(&self) -> String {
        match self {
            Self::BadUrl(raw) if raw == "hash" => "hash".to_string(),
            Self::BadUrl(_) => "TypeError: Invalid URL".to_string(),
            Self::Scheme => "expected a ws: or wss: url".to_string(),
            Self::BadProtocol => "Invalid Sec-WebSocket-Protocol value".to_string(),
            Self::NotOpen => "Sent before connected.".to_string(),
            Self::BadCloseCode => "invalid code".to_string(),
            Self::BadCloseReason(bytes) => {
                format!("Reason must be less than 123 bytes; received {bytes}")
            }
            Self::UnknownHandle(handle) => {
                format!("The websocket handle {handle} is not live in this host")
            }
        }
    }

    fn to_json(&self) -> Value {
        json!({ "name": self.name(), "code": self.code(), "message": self.message() })
    }
}

/// The sockets this host is holding for the current runtime.
///
/// Per-runtime, like [`crate::web_binary::BinaryStore`]: a second
/// extension in the same host cannot address the first one's connections.
#[derive(Debug, Default)]
pub(crate) struct SocketStore {
    inner: ParkingMutex<HashMap<u64, std::sync::Arc<Socket>>>,
    next: AtomicU64,
}

impl SocketStore {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn insert(&self, socket: std::sync::Arc<Socket>) -> u64 {
        // 0 is never a handle: JS reads a missing slot as "absent", so
        // the counter starts its answer at 1.
        let handle = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.inner.lock().insert(handle, socket);
        handle
    }

    fn get(&self, handle: u64) -> Option<std::sync::Arc<Socket>> {
        self.inner.lock().get(&handle).cloned()
    }

    fn remove(&self, handle: u64) {
        self.inner.lock().remove(&handle);
    }

    /// Abort every live socket. Called from [`crate::host::Inner::drop`]
    /// so a connection cannot outlive the host that opened it: the
    /// thread owns a real file descriptor, and a dropped host that left
    /// one open would keep a peer waiting on a socket nobody reads.
    pub(crate) fn abort_all(&self) {
        let sockets: Vec<std::sync::Arc<Socket>> = self.inner.lock().values().cloned().collect();
        for socket in sockets {
            let _ = socket.commands.send(Command::Abort);
        }
        self.inner.lock().clear();
    }

    /// The URL as node would report it: parsed, scheme normalised, and
    /// `http:` / `https:` rewritten to `ws:` / `wss:`.
    ///
    /// The rewriting is not a nicety — measured on node v24.16.0,
    /// `new WebSocket("http://h/")` succeeds and reports `url` as
    /// `"ws://h/"`, and `https:` becomes `"wss://h/"`. A host that
    /// refused them would break an extension that passes an `http` URL
    /// because that is what the surrounding config already had.
    fn normalise_url(raw: &str) -> Result<url::Url, SocketError> {
        let parsed = url::Url::parse(raw).map_err(|_| SocketError::BadUrl(raw.to_string()))?;
        // A fragment is refused rather than dropped: measured, node
        // raises `SyntaxError` with the message `hash`. Reproducing the
        // wording is the point — it is what an extension matching on the
        // string sees.
        if parsed.fragment().is_some() {
            return Err(SocketError::BadUrl("hash".to_string()));
        }
        let rewritten = match parsed.scheme() {
            "ws" | "wss" => parsed,
            "http" => with_scheme(&parsed, "ws"),
            "https" => with_scheme(&parsed, "wss"),
            _ => return Err(SocketError::Scheme),
        };
        Ok(rewritten)
    }
}

/// `Url::set_scheme` cannot fail for the four schemes this module allows,
/// and the fallback keeps the original rather than panicking.
fn with_scheme(parsed: &url::Url, scheme: &str) -> url::Url {
    let mut clone = parsed.clone();
    clone.set_scheme(scheme).ok();
    clone
}

/// The socket thread: own the connection, drain commands, report events.
fn run_socket(
    url: String,
    protocols: Vec<String>,
    commands: Receiver<Command>,
    events: tokio_mpsc::UnboundedSender<Event>,
    socket: std::sync::Arc<Socket>,
) {
    let handshake = connect(&url, &protocols);
    let (mut ws, protocol, extensions) = match handshake {
        Ok(handshake) => handshake,
        Err(error) => {
            let _ = events.send(Event::Error(error));
            socket.state.store(3, Ordering::Relaxed);
            // node fires `error` and then `close` with 1006, so the
            // prelude sees two events even for a refused connection.
            let _ = events.send(Event::Close {
                code: 1006,
                reason: String::new(),
                was_clean: false,
            });
            return;
        }
    };

    // A read timeout is what lets one thread serve both directions; the
    // `WouldBlock` it produces is handled below rather than treated as a
    // transport failure.
    set_read_timeout(ws.get_ref(), READ_POLL);

    socket.negotiated.lock().0 = protocol.clone();
    socket.negotiated.lock().1 = extensions.clone();
    socket.state.store(1, Ordering::Relaxed);
    let _ = events.send(Event::Open {
        protocol,
        extensions,
    });

    let mut sent_close: Option<(Option<u16>, String)> = None;
    let mut close_deadline: Option<Instant> = None;

    loop {
        // Outbound first: a `send` that arrived while the read below was
        // blocked should go out before the next frame is waited for.
        let mut aborted = false;
        loop {
            match commands.try_recv() {
                Ok(Command::Text(text)) => {
                    let len = text.len() as u64;
                    if ws.send(Message::text(text)).is_ok() {
                        socket.buffered.fetch_sub(len, Ordering::Relaxed);
                    }
                }
                Ok(Command::Binary(bytes)) => {
                    let len = bytes.len() as u64;
                    if ws.send(Message::binary(bytes)).is_ok() {
                        socket.buffered.fetch_sub(len, Ordering::Relaxed);
                    }
                }
                Ok(Command::Close(code, reason)) => {
                    // `None` is `close()` with no arguments, and node sends
                    // a close frame with an empty body for it — no status
                    // code at all. A code turns into the RFC 6455 body:
                    // two bytes of code, then the reason as UTF-8.
                    let close = match code {
                        None => ws.close(None),
                        Some(code) => ws.close(Some(tungstenite::protocol::CloseFrame {
                            code: code.into(),
                            reason: reason.clone().into(),
                        })),
                    };
                    socket.state.store(2, Ordering::Relaxed);
                    sent_close = Some((code, reason));
                    close_deadline = Some(Instant::now() + CLOSE_GRACE);
                    if close.is_err() {
                        break;
                    }
                    let _ = ws.flush();
                }
                Ok(Command::Abort) => {
                    aborted = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    aborted = true;
                    break;
                }
            }
        }
        if aborted {
            break;
        }
        if close_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            break;
        }

        match ws.read() {
            Ok(Message::Text(text)) => {
                let _ = events.send(Event::Text(text.to_string()));
            }
            Ok(Message::Binary(bytes)) => {
                let _ = events.send(Event::Binary(bytes.to_vec()));
            }
            Ok(Message::Close(frame)) => {
                // The peer's close frame ends the conversation. If it
                // carried no code at all the connection still closed the
                // way RFC 6455 says it may, and node reports 1005 — but
                // an *empty* close frame is what a clean teardown looks
                // like, so the event carries a real code and clean=true.
                let (code, reason) = match frame {
                    Some(frame) => (u16::from(frame.code), frame.reason.to_string()),
                    None => (1005, String::new()),
                };
                let _ = ws.close(None);
                let _ = ws.flush();
                socket.state.store(3, Ordering::Relaxed);
                let _ = events.send(Event::Close {
                    code,
                    reason,
                    was_clean: true,
                });
                return;
            }
            Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_)) => {}
            Err(WsError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => break,
            Err(error) => {
                let _ = events.send(Event::Error(error.to_string()));
                break;
            }
        }
    }

    // Reaching here means the socket ended without a close frame: either
    // the peer dropped it, `close()` was sent and the peer never answered,
    // or the extension aborted it. Node fires `error` and *then* `close`
    // with 1006 whenever no close frame was received, which is this whole
    // path — `_onSocketClose` in undici checks exactly that condition.
    socket.state.store(3, Ordering::Relaxed);
    let _ = events.send(Event::Error(String::new()));
    let (code, reason, was_clean) = match sent_close {
        // A local `close(1000)` still reports 1000 after the peer dropped
        // the connection; only `wasClean` says the handshake never
        // finished. `close()` with no code reports 1005, like node.
        Some((code, reason)) => (code.unwrap_or(1005), reason, false),
        None => (1006, String::new(), false),
    };
    let _ = events.send(Event::Close {
        code,
        reason,
        was_clean,
    });
}

/// Perform the opening handshake with the protocols offered, and read
/// back what the server agreed to.
///
/// `protocol` and `extensions` come off the *response*, not off what was
/// offered: node reports the negotiated subprotocol and an empty string
/// when the server declined every offer, and an extension that reads
/// `ws.protocol` before `open` gets `""` either way.
fn connect(
    url: &str,
    protocols: &[String],
) -> Result<
    (
        tungstenite::WebSocket<MaybeTlsStream<std::net::TcpStream>>,
        String,
        String,
    ),
    String,
> {
    use tungstenite::client::IntoClientRequest;

    let mut request = url
        .into_client_request()
        .map_err(|error| format!("{error}"))?;
    if !protocols.is_empty() {
        let joined = protocols.join(", ");
        let value = tungstenite::http::HeaderValue::from_str(&joined)
            .map_err(|_| "Invalid Sec-WebSocket-Protocol value".to_string())?;
        request
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", value);
    }
    let (socket, response) = tungstenite::connect(request).map_err(|error| error.to_string())?;
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    let protocol = header("Sec-WebSocket-Protocol");
    // Two rules that are undici's and not the RFC's, measured on node
    // v24.16.0 (`lib/web/websocket/connection.js`):
    //
    //  * a client that offered subprotocols and a server that selected
    //    none fails the connection — node does not accept the RFC's
    //    "decline every offer" outcome;
    //  * a selection that was not offered fails it too, and the header is
    //    compared as one whole value, so a comma list is never a match.
    //
    // Both surface as `error` + `close` 1006, which is what the thread's
    // failure path already sends.
    if !protocols.is_empty() && protocol.is_empty() {
        return Err("Server did not respond with sent protocols.".to_string());
    }
    if !protocol.is_empty() && !protocols.iter().any(|offered| offered == &protocol) {
        return Err("Protocol was not set in the opening handshake.".to_string());
    }
    let extensions = header("Sec-WebSocket-Extensions");
    Ok((socket, protocol, extensions))
}

/// Give the socket a read timeout so the thread can poll its command
/// queue. Best effort: a stream that refuses the option still works, it
/// just cannot be interrupted mid-read.
fn set_read_timeout(stream: &MaybeTlsStream<std::net::TcpStream>, timeout: Duration) {
    match stream {
        MaybeTlsStream::Plain(stream) => {
            let _ = stream.set_read_timeout(Some(timeout));
        }
        MaybeTlsStream::Rustls(stream) => {
            let _ = stream.sock.set_read_timeout(Some(timeout));
        }
        _ => {}
    }
}

/// Validate a subprotocol the way node does: a non-empty RFC 7230 token,
/// never repeated. Measured — a bad token, an empty string and a
/// duplicate all raise the same `SyntaxError`.
fn validate_protocol(protocol: &str, seen: &mut Vec<String>) -> Result<(), SocketError> {
    // The repeat check is *case-insensitive*: undici compares
    // `protocols.map((p) => p.toLowerCase())` as a `Set`, so `["a", "A"]`
    // is the same `SyntaxError` as `["a", "a"]`.
    if protocol.is_empty()
        || !is_token(protocol)
        || seen.iter().any(|s| s.eq_ignore_ascii_case(protocol))
    {
        return Err(SocketError::BadProtocol);
    }
    seen.push(protocol.to_string());
    Ok(())
}

/// RFC 7230 `token`: the separators are excluded, and every other visible
/// ASCII character is allowed.
fn is_token(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c))
}

/// One `webSocket.*` operation, from [`crate::host`]'s op table.
///
/// `Ok` carries the value, `Err` the JSON of a throwable — the same
/// contract [`crate::web_binary::binary_call`] has.
pub(crate) fn socket_call(op: &str, args: &Value, store: &SocketStore) -> Result<Value, Value> {
    match op {
        "webSocket.open" => {
            let raw_url = args.get("url").and_then(Value::as_str).unwrap_or("");
            let url = SocketStore::normalise_url(raw_url).map_err(|error| error.to_json())?;
            // The protocols arrive already stringified; what is left is
            // the token rule, which is a property of the bytes and not of
            // any JS value.
            let offered = args
                .get("protocols")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut seen = Vec::with_capacity(offered.len());
            for protocol in &offered {
                let protocol = protocol.as_str().unwrap_or("");
                validate_protocol(protocol, &mut seen).map_err(|error| error.to_json())?;
            }

            let (command_tx, command_rx) = channel();
            let (event_tx, event_rx) = tokio_mpsc::unbounded_channel();
            let socket = std::sync::Arc::new(Socket {
                commands: command_tx,
                events: TokioMutex::new(event_rx),
                state: AtomicU8::new(0),
                buffered: AtomicU64::new(0),
                negotiated: ParkingMutex::new((String::new(), String::new())),
            });
            let handle = store.insert(socket.clone());
            let thread_url = url.to_string();
            let thread_protocols = seen;
            let thread_socket = socket.clone();
            std::thread::Builder::new()
                .name(format!("pi-ws-{handle}"))
                .spawn(move || {
                    run_socket(
                        thread_url,
                        thread_protocols,
                        command_rx,
                        event_tx,
                        thread_socket,
                    )
                })
                .map_err(|error| SocketError::BadUrl(error.to_string()).to_json())?;
            Ok(json!({ "handle": handle, "url": url.to_string() }))
        }
        "webSocket.info" => {
            let handle = args.get("handle").and_then(Value::as_u64).unwrap_or(0);
            let socket = live(store, handle)?;
            Ok(socket_info(&socket))
        }
        "webSocket.send" => {
            let handle = args.get("handle").and_then(Value::as_u64).unwrap_or(0);
            let socket = live(store, handle)?;
            let state = socket.state.load(Ordering::Relaxed);
            if state == 0 {
                return Err(SocketError::NotOpen.to_json());
            }
            // Once the socket is CLOSING or CLOSED, `send` is a silent
            // no-op rather than a throw: node checks `isConnecting` for the
            // `InvalidStateError` and then returns for every other state.
            if state != 1 {
                return Ok(Value::Null);
            }
            let command = match args.get("binary").and_then(Value::as_bool) {
                Some(true) => {
                    let encoded = args.get("base64").and_then(Value::as_str).unwrap_or("");
                    let bytes = BASE64.decode(encoded).unwrap_or_default();
                    socket
                        .buffered
                        .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                    Command::Binary(bytes)
                }
                _ => {
                    let text = args.get("text").and_then(Value::as_str).unwrap_or("");
                    socket
                        .buffered
                        .fetch_add(text.len() as u64, Ordering::Relaxed);
                    Command::Text(text.to_string())
                }
            };
            // A disconnected thread means the socket died between the
            // state read and the send; node's `send` on a dead socket is a
            // silent no-op, so this is too.
            let _ = socket.commands.send(command);
            Ok(Value::Null)
        }
        "webSocket.close" => {
            let handle = args.get("handle").and_then(Value::as_u64).unwrap_or(0);
            let socket = live(store, handle)?;
            // `null` is "no code given", which is not the same as `0`: node
            // sends a close frame with an *empty body* for `close()`, and
            // `close(undefined, "r")` still sends 1000 with the reason.
            let mut code = args.get("code").and_then(Value::as_u64).map(|c| c as u16);
            let reason = args
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            // Node validates the code first and the reason second, and it
            // allows a reason of exactly 123 bytes even though its own
            // message says "less than 123".
            if let Some(code) = code {
                if !(code == 1000 || (3000..=4999).contains(&code)) {
                    return Err(SocketError::BadCloseCode.to_json());
                }
            }
            if reason.len() > 123 {
                return Err(SocketError::BadCloseReason(reason.len()).to_json());
            }
            if code.is_none() && !reason.is_empty() {
                code = Some(1000);
            }
            let state = socket.state.load(Ordering::Relaxed);
            if state < 2 {
                socket.state.store(2, Ordering::Relaxed);
                if state == 0 {
                    // Still connecting: node aborts the attempt instead of
                    // finishing a handshake only to close it again, which
                    // makes `close()` on a connecting socket an `error`
                    // followed by `close` 1006.
                    let _ = socket.commands.send(Command::Abort);
                } else {
                    let _ = socket.commands.send(Command::Close(code, reason));
                }
            }
            Ok(Value::Null)
        }
        "webSocket.release" => {
            let handle = args.get("handle").and_then(Value::as_u64).unwrap_or(0);
            if let Some(socket) = store.get(handle) {
                // The finalizer can fire after an explicit release; sending
                // `Abort` twice is free because the channel is gone the
                // second time.
                let _ = socket.commands.send(Command::Abort);
            }
            store.remove(handle);
            Ok(Value::Null)
        }
        _ => Err(SocketError::UnknownHandle(0).to_json()),
    }
}

/// The socket a handle names, or the refusal node gives for a dead one.
fn live(store: &SocketStore, handle: u64) -> Result<std::sync::Arc<Socket>, Value> {
    store
        .get(handle)
        .ok_or_else(|| SocketError::UnknownHandle(handle).to_json())
}

/// The accessors the prelude reads back: `readyState` and the two
/// negotiation results.
fn socket_info(socket: &Socket) -> Value {
    let negotiated = socket.negotiated.lock();
    json!({
        "readyState": socket.state.load(Ordering::Relaxed),
        "bufferedAmount": socket.buffered.load(Ordering::Relaxed),
        "protocol": negotiated.0,
        "extensions": negotiated.1,
    })
}

/// Await the next event on a socket.
///
/// This is the one async op: an extension's `await` on the promise the
/// prelude's pump loop holds is what lets the engine make progress while
/// the socket is idle.
pub(crate) async fn socket_next(store: &SocketStore, handle: u64) -> Result<Value, Value> {
    let socket = live(store, handle)?;
    let mut events = socket.events.lock().await;
    match events.recv().await {
        Some(event) => Ok(event.to_json()),
        // Every sender is gone: the thread finished and the entry was
        // released. The pump loop treats this as "stop".
        None => Ok(json!({ "kind": "none" })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_normalisation_matches_node() {
        let cases = [
            ("ws://127.0.0.1:1", "ws://127.0.0.1:1/"),
            ("WS://127.0.0.1:1", "ws://127.0.0.1:1/"),
            ("http://127.0.0.1:1", "ws://127.0.0.1:1/"),
            ("https://127.0.0.1:1", "wss://127.0.0.1:1/"),
            ("ws://u:p@127.0.0.1:1", "ws://u:p@127.0.0.1:1/"),
        ];
        for (input, want) in cases {
            let got = SocketStore::normalise_url(input).expect(input).to_string();
            assert_eq!(got, want, "{input}");
        }
    }

    #[test]
    fn url_refusals_match_node() {
        assert_eq!(
            SocketStore::normalise_url("not a url"),
            Err(SocketError::BadUrl("not a url".into()))
        );
        assert_eq!(
            SocketStore::normalise_url(""),
            Err(SocketError::BadUrl(String::new()))
        );
        assert_eq!(
            SocketStore::normalise_url("ftp://h/"),
            Err(SocketError::Scheme)
        );
        assert_eq!(
            SocketStore::normalise_url("ws://h/#f"),
            Err(SocketError::BadUrl("hash".into()))
        );
    }

    #[test]
    fn protocol_tokens_follow_rfc_7230() {
        let mut seen = Vec::new();
        assert!(validate_protocol("chat", &mut seen).is_ok());
        assert!(validate_protocol("mcp.v1", &mut seen).is_ok());
        assert_eq!(
            validate_protocol("chat", &mut seen),
            Err(SocketError::BadProtocol)
        );
        let mut seen = Vec::new();
        assert_eq!(
            validate_protocol("has space", &mut seen),
            Err(SocketError::BadProtocol)
        );
        let mut seen = Vec::new();
        assert_eq!(
            validate_protocol("", &mut seen),
            Err(SocketError::BadProtocol)
        );
    }
}
