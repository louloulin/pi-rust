//! `node:http`'s listener half: a real HTTP server the extension host owns.
//!
//! The module object and the Node-shaped `Server` / `IncomingMessage` /
//! `ServerResponse` classes are a JavaScript fragment
//! (`runtime/http-module.js`); the socket cannot be. Binding a port,
//! accepting a connection, parsing a request line and writing a response are
//! host work, and `tiny_http` is the crate that does them without pulling an
//! async runtime into the extension host.
//!
//! # Why one OS thread per server
//!
//! `tiny_http` is blocking and thread-oriented. Running it on
//! `tokio::task::spawn_blocking` would occupy a blocking-pool slot for the
//! whole life of the listener, and that pool is sized for short blocking
//! calls. A dedicated thread per *server* (not per connection) is the shape
//! the crate is written for, and the thread count is bounded by how many
//! `createServer(...).listen(...)` calls one extension makes.
//!
//! # The request/response handshake
//!
//! The accept thread parses a request and sends a descriptor (JSON, body
//! base64) to JavaScript, then blocks on a channel for the response.
//! `host_http_respond` answers it from the `res.end()` call site. A handler
//! that never answers is bounded by [`RESPONSE_TIMEOUT`], so a dropped
//! `ServerResponse` cannot pin a connection open forever.
//!
//! # Ownership
//!
//! Each server records the extension that opened it. `respond` and `close`
//! are reachable from outside a host dispatch — a timer, or the request
//! callback itself — where the pending-extension slot is empty, so the
//! registry, not the call-time actor, is the authority on who owns a request
//! id.

use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use base64::Engine as _;
use parking_lot::Mutex;
use tokio::sync::mpsc::UnboundedSender;

/// Largest request body the host will buffer before answering `413`.
///
/// Node itself has no body limit — the application decides. This host has to
/// buffer the body to hand it across the JSON boundary, so a limit is the
/// difference between a bounded allocation and a request that can make the
/// host allocate arbitrarily. 8 MiB is far above what an extension callback
/// server carries (the OAuth code exchange is a GET with query parameters)
/// and far below anything that would hurt.
pub(crate) const MAX_REQUEST_BODY_BYTES: usize = 8 * 1024 * 1024;

/// How long a handler has to answer a request before the connection is
/// closed with `504`.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(120);

/// How long the accept loop sleeps between shutdown checks. Also the upper
/// bound on how long `close` waits for the thread to acknowledge it.
const ACCEPT_TICK: Duration = Duration::from_millis(50);

/// How long `close` waits for the accept thread to stop before detaching it.
const CLOSE_GRACE: Duration = Duration::from_secs(2);

/// A listener failure the JS side turns into a Node-shaped error.
#[derive(Debug)]
pub(crate) struct HttpError {
    /// Node-shaped error code (`EADDRINUSE`, `ERR_PI_HTTP_...`).
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

impl HttpError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

/// One request the accept thread has parsed and is waiting to answer.
pub(crate) struct HttpResponse {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

/// What the accept thread sends to the JavaScript side.
#[derive(Debug)]
pub(crate) enum HttpEvent {
    /// A parsed request, as the descriptor JSON the fragment decodes.
    Request(String),
    /// The listener stopped (closed by the extension, or failed).
    Closed,
}

struct PendingRequest {
    server_id: u64,
    responder: Sender<HttpResponse>,
}

struct ServerEntry {
    /// The extension that called `listen`, when there was one.
    ///
    /// Recorded, not read: the registry has no per-extension teardown yet, so
    /// nothing asks who owns a server today. It is kept because the answer is
    /// only available at `listen` time — once the accept thread is running,
    /// the owner is knowable only from here — and a teardown that could not
    /// see it would have to guess.
    #[allow(dead_code)]
    owner: Option<String>,
    shutdown: Arc<AtomicBool>,
    /// Unblocks a thread parked in `recv_timeout`.
    unblock: Box<dyn Fn() + Send + Sync>,
    thread: Option<JoinHandle<()>>,
    /// Signals that the accept thread is about to return.
    done: mpsc::Receiver<()>,
}

struct Registry {
    /// Starts at 1, not 0: the JavaScript side reads id `0` as "this server
    /// is not listening" (what `address()` returning `null` means, and what
    /// a `close()` on a server that never bound has to be idempotent
    /// against), so a host that handed out 0 for the first listener would
    /// make a live server look closed.
    next_server: AtomicU64,
    next_request: AtomicU64,
    servers: Mutex<HashMap<u64, ServerEntry>>,
    pending: Mutex<HashMap<u64, PendingRequest>>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            next_server: AtomicU64::new(1),
            next_request: AtomicU64::new(1),
            servers: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
        }
    }
}

/// Every live HTTP listener in one runtime.
///
/// Cloning shares the registry, which is what the host stores and what the
/// native functions capture.
#[derive(Clone, Default)]
pub(crate) struct HttpServers {
    registry: Arc<Registry>,
}

impl HttpServers {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Bind `host:port` and start serving on a dedicated thread.
    ///
    /// Binding happens on the calling thread, so a failure (`EADDRINUSE`,
    /// `EACCES`) is returned to the caller instead of surfacing later as a
    /// missing `listening` event. `port` may be `0`, and the bound port is
    /// what comes back.
    pub(crate) fn listen(
        &self,
        owner: Option<String>,
        port: u16,
        host: &str,
        events: UnboundedSender<HttpEvent>,
    ) -> Result<(u64, u16), HttpError> {
        let server = tiny_http::Server::http(bind_addr(host, port)).map_err(bind_error)?;
        let bound_port = server
            .server_addr()
            .to_ip()
            .map_or(port, |address| address.port());
        let server = Arc::new(server);

        let server_id = self.registry.next_server.fetch_add(1, Ordering::Relaxed);
        let shutdown = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = mpsc::channel();

        let unblock_source = Arc::clone(&server);
        let unblock: Box<dyn Fn() + Send + Sync> = Box::new(move || unblock_source.unblock());

        let registry = Arc::clone(&self.registry);
        let thread_shutdown = Arc::clone(&shutdown);
        let handle = std::thread::Builder::new()
            .name(format!("pi-http-{server_id}"))
            .spawn(move || {
                serve(&server, &registry, server_id, &events, &thread_shutdown);
                // Sent before the thread returns, so `close` can join
                // without a timeout of its own.
                let _ = done_tx.send(());
            })
            .map_err(|error| {
                HttpError::new(
                    "ERR_PI_HTTP_LISTEN_FAILED",
                    format!("could not start the http server thread: {error}"),
                )
            })?;

        self.registry.servers.lock().insert(
            server_id,
            ServerEntry {
                owner,
                shutdown,
                unblock,
                thread: Some(handle),
                done: done_rx,
            },
        );

        Ok((server_id, bound_port))
    }

    /// Answer the request `request_id`, if it is still waiting.
    pub(crate) fn respond(&self, request_id: u64, response: HttpResponse) -> Result<(), HttpError> {
        let mut response = response;
        response.headers = merge_headers(response.headers);
        let pending = self.registry.pending.lock().remove(&request_id);
        let Some(pending) = pending else {
            return Err(HttpError::new(
                "ERR_PI_HTTP_UNKNOWN_REQUEST",
                format!("no HTTP request with id {request_id} is waiting for a response"),
            ));
        };
        pending.responder.send(response).map_err(|_| {
            HttpError::new(
                "ERR_PI_HTTP_REQUEST_GONE",
                format!("the connection for HTTP request {request_id} was already closed"),
            )
        })
    }

    /// Stop accepting on `server_id` and release the port.
    pub(crate) fn close(&self, server_id: u64) -> Result<(), HttpError> {
        let Some(entry) = self.registry.servers.lock().remove(&server_id) else {
            return Err(HttpError::new(
                "ERR_PI_HTTP_UNKNOWN_SERVER",
                format!("no HTTP server with id {server_id} is listening"),
            ));
        };

        entry.shutdown.store(true, Ordering::SeqCst);
        (entry.unblock)();

        // A handler waiting for `res.end()` would otherwise hold the accept
        // thread for `RESPONSE_TIMEOUT`; dropping the responder wakes it
        // immediately, and it answers `504` to a connection nobody is
        // listening on any more.
        self.registry
            .pending
            .lock()
            .retain(|_, pending| pending.server_id != server_id);

        if entry.done.recv_timeout(CLOSE_GRACE).is_ok() {
            if let Some(thread) = entry.thread {
                let _ = thread.join();
            }
        }
        // A thread that did not acknowledge in time is detached rather than
        // joined: the port is already released for accept (the listener
        // socket was dropped with the `Server`), and blocking the
        // JavaScript thread on a client that stopped reading would be a
        // worse failure than a short-lived extra thread.
        Ok(())
    }

    /// Whether `server_id` is still in the registry.
    ///
    /// The production paths do not need this: `respond` drains `pending` and
    /// `close` removes the entry, and both already treat a miss as the
    /// answer. What the round-trip test wants is the narrower claim that
    /// `close` really unregisters rather than only flagging the thread, and
    /// that is a property of the map, not of any one call site.
    #[cfg(test)]
    fn is_registered(&self, server_id: u64) -> bool {
        self.registry.servers.lock().contains_key(&server_id)
    }

    /// The extension that opened `server_id`, when the registry knows it.
    #[cfg(test)]
    fn owner_of(&self, server_id: u64) -> Option<String> {
        self.registry
            .servers
            .lock()
            .get(&server_id)
            .and_then(|entry| entry.owner.clone())
    }
}
impl Drop for HttpServers {
    fn drop(&mut self) {
        let entries: Vec<ServerEntry> = {
            let mut servers = self.registry.servers.lock();
            servers.drain().map(|(_, entry)| entry).collect()
        };
        for entry in entries {
            entry.shutdown.store(true, Ordering::SeqCst);
            (entry.unblock)();
        }
    }
}

/// Collapse repeated header fields into the one line each name gets.
///
/// A JavaScript `ServerResponse` holds an ordered *list* of pairs, because
/// that is what lets `appendHeader` add a second value without losing the
/// first. HTTP, on the other hand, sends one field line per name — a client
/// that receives `x-trace: one` and `x-trace: two` as two lines sees two
/// headers, where Node's single `x-trace` line reads as one. So the merge
/// happens here, at the wire, rather than in the fragment: it is the last
/// place that can be sure what the handler meant.
///
/// `set-cookie` is the exception every HTTP stack makes, because its value
/// is defined to be a list and joining two cookies into one line produces a
/// header no client will parse.
fn merge_headers(headers: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut merged: Vec<(String, String)> = Vec::with_capacity(headers.len());
    for (name, value) in headers {
        let key = name.to_ascii_lowercase();
        if key == "set-cookie" {
            merged.push((name, value));
            continue;
        }
        match merged
            .iter_mut()
            .find(|(existing, _)| existing.to_ascii_lowercase() == key)
        {
            Some((_, existing)) => {
                existing.push_str(", ");
                existing.push_str(&value);
            }
            None => merged.push((name, value)),
        }
    }
    merged
}

/// The accept loop for one listener.
fn serve(
    server: &Arc<tiny_http::Server>,
    registry: &Arc<Registry>,
    server_id: u64,
    events: &UnboundedSender<HttpEvent>,
    shutdown: &AtomicBool,
) {
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        match server.recv_timeout(ACCEPT_TICK) {
            Ok(Some(request)) => handle_request(registry, server_id, events, request),
            Ok(None) => {}
            // `unblock()` is implemented as an error out of `recv`, so the
            // error arm is the shutdown path. A genuine accept error lands
            // here too, and stopping is right for that as well: the
            // listener can no longer produce requests.
            Err(_) => break,
        }
    }
    let _ = events.send(HttpEvent::Closed);
}

/// Parse one request and answer it from the JavaScript side.
fn handle_request(
    registry: &Arc<Registry>,
    server_id: u64,
    events: &UnboundedSender<HttpEvent>,
    mut request: tiny_http::Request,
) {
    let method = request.method().as_str().to_string();
    let url = request.url().to_string();
    let http_version = request.http_version().to_string();
    let remote_address = request.remote_addr().map(ToString::to_string);
    let headers: Vec<(String, String)> = request
        .headers()
        .iter()
        .map(|header| {
            (
                header.field.as_str().to_string(),
                header.value.as_str().to_string(),
            )
        })
        .collect();

    let body = match read_body(&mut request) {
        Ok(body) => body,
        Err(TooLarge) => {
            let _ = request.respond(text_response(
                413,
                "pi extension host: request body exceeds the 8 MiB host limit",
            ));
            return;
        }
    };

    let request_id = registry.next_request.fetch_add(1, Ordering::Relaxed);
    let (responder, response_rx) = mpsc::channel();
    registry.pending.lock().insert(
        request_id,
        PendingRequest {
            server_id,
            responder,
        },
    );

    let descriptor = serde_json::json!({
        "serverId": server_id,
        "requestId": request_id,
        "method": method,
        "url": url,
        "httpVersion": http_version,
        "headers": headers,
        "remoteAddress": remote_address,
        "body": base64::engine::general_purpose::STANDARD.encode(&body),
    })
    .to_string();

    if events.send(HttpEvent::Request(descriptor)).is_err() {
        // The runtime is gone. Dropping the request closes the connection,
        // which is the only honest answer left.
        registry.pending.lock().remove(&request_id);
        return;
    }

    let response = response_rx
        .recv_timeout(RESPONSE_TIMEOUT)
        .unwrap_or_else(|_| HttpResponse {
            status: 504,
            headers: vec![(
                "content-type".to_string(),
                "text/plain; charset=utf-8".to_string(),
            )],
            body: b"pi extension host: the request handler did not call res.end()".to_vec(),
        });
    let _ = request.respond(into_tiny_response(response));
}

/// Distinguishes "the body was read" from "the body was refused".
struct TooLarge;

fn read_body(request: &mut tiny_http::Request) -> Result<Vec<u8>, TooLarge> {
    // A request with no `Content-Length` and no `Transfer-Encoding` has no
    // body, and that has to be decided from the headers rather than by
    // reading: `as_reader` on such a request is the raw connection, so
    // `read_to_end` on it waits for the peer to close -- and a keep-alive
    // client (every real one) does not, which would park the accept thread
    // for the whole response timeout and answer `504` to a request that
    // arrived perfectly.
    let Some(length) = request.body_length() else {
        return Ok(Vec::new());
    };
    if length > MAX_REQUEST_BODY_BYTES {
        return Err(TooLarge);
    }
    let mut body = Vec::new();
    let mut reader = request
        .as_reader()
        .take((MAX_REQUEST_BODY_BYTES + 1) as u64);
    if reader.read_to_end(&mut body).is_err() {
        // The client hung up mid-body. The request is still answerable, and
        // an empty body is the honest reading of what arrived.
        return Ok(Vec::new());
    }
    if body.len() > MAX_REQUEST_BODY_BYTES {
        return Err(TooLarge);
    }
    Ok(body)
}

fn into_tiny_response(response: HttpResponse) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    // The fragment validates header names and values before it calls
    // `host_http_respond` (Node's `ERR_INVALID_HTTP_TOKEN` /
    // `ERR_INVALID_CHAR`), so a header that cannot be rendered here is a
    // fragment bug. Dropping it keeps the response writable instead of
    // turning a whole request into a host error.
    let headers = response
        .headers
        .iter()
        .filter_map(|(name, value)| {
            tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes()).ok()
        })
        .collect::<Vec<_>>();
    let length = response.body.len();
    tiny_http::Response::new(
        tiny_http::StatusCode(response.status),
        headers,
        std::io::Cursor::new(response.body),
        Some(length),
        None,
    )
}

fn text_response(status: u16, message: &str) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    let body = message.as_bytes().to_vec();
    let length = body.len();
    tiny_http::Response::new(
        tiny_http::StatusCode(status),
        vec![tiny_http::Header::from_bytes(
            &b"Content-Type"[..],
            &b"text/plain; charset=utf-8"[..],
        )
        .unwrap_or_else(|_| {
            tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"text/plain"[..])
                .expect("static header is valid ASCII")
        })],
        std::io::Cursor::new(body),
        Some(length),
        None,
    )
}

/// `host:port`, with IPv6 literals bracketed and an empty host meaning
/// "every interface" (Node's default for `listen(port)`).
fn bind_addr(host: &str, port: u16) -> String {
    let host = host.trim();
    if host.is_empty() {
        return format!("0.0.0.0:{port}");
    }
    if host.contains(':') && !host.starts_with('[') {
        return format!("[{host}]:{port}");
    }
    format!("{host}:{port}")
}

fn bind_error(error: Box<dyn std::error::Error + Send + Sync + 'static>) -> HttpError {
    // `tiny_http` boxes whatever `TcpListener::bind` returned, so the
    // `io::ErrorKind` is still readable through the chain.
    let io_kind = error
        .downcast_ref::<std::io::Error>()
        .map(std::io::Error::kind);
    let code = match io_kind {
        Some(std::io::ErrorKind::AddrInUse) => "EADDRINUSE",
        Some(std::io::ErrorKind::PermissionDenied) => "EACCES",
        Some(std::io::ErrorKind::AddrNotAvailable) => "EADDRNOTAVAIL",
        _ => "ERR_PI_HTTP_LISTEN_FAILED",
    };
    HttpError::new(code, error.to_string())
}

/// Resolve a listen address without binding, without opening a socket.
///
/// `bind_addr` produces the string `TcpListener::bind` would take, and the
/// two can disagree — a host that is not an address literal, a port already
/// in use. Checking the one without the other is what makes this worth a
/// test-only helper.
#[cfg(test)]
fn resolves(host: &str, port: u16) -> bool {
    use std::net::ToSocketAddrs as _;
    bind_addr(host, port)
        .to_socket_addrs()
        .is_ok_and(|mut addrs| addrs.next().is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    // `Read` comes in through `use super::*`; only `Write` is new here.
    use std::io::Write as _;
    use std::net::TcpStream;

    /// Read a response to end of stream, with a deadline.
    ///
    /// A client-side read that waits for a close is only safe because every
    /// request here asks for `Connection: close`; the deadline is the
    /// backstop that turns a regression into a failing test rather than a
    /// hung suite.
    fn read_response(client: &mut TcpStream) -> String {
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("set read timeout");
        let mut out: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            match client.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => out.extend_from_slice(&chunk[..read]),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    break
                }
                Err(error) => panic!("read response: {error}"),
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Drive one request through the registry and answer it.
    fn round_trip(
        servers: &HttpServers,
        server_id: u64,
        port: u16,
        events: &mut tokio::sync::mpsc::UnboundedReceiver<HttpEvent>,
    ) -> String {
        let mut client = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        client
            .write_all(
                b"GET /oauth?code=abc HTTP/1.1\r\nHost: localhost\r\nAccept: */*\r\nConnection: close\r\n\r\n",
            )
            .expect("write request");

        let descriptor = match events.blocking_recv() {
            Some(HttpEvent::Request(descriptor)) => descriptor,
            other => panic!("expected a request event, got {other:?}"),
        };
        let parsed: serde_json::Value = serde_json::from_str(&descriptor).expect("descriptor");
        assert_eq!(parsed["method"], "GET");
        assert_eq!(parsed["url"], "/oauth?code=abc");
        assert_eq!(parsed["serverId"], server_id);
        let request_id = parsed["requestId"].as_u64().expect("request id");

        servers
            .respond(
                request_id,
                HttpResponse {
                    status: 200,
                    headers: vec![(
                        "content-type".to_string(),
                        "text/html; charset=utf-8".to_string(),
                    )],
                    body: b"<h1>done</h1>".to_vec(),
                },
            )
            .expect("respond");

        read_response(&mut client)
    }

    #[test]
    fn a_request_round_trips_through_the_registry() {
        let servers = HttpServers::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (server_id, port) = servers
            .listen(Some("ext".to_string()), 0, "127.0.0.1", tx)
            .expect("listen");
        assert_ne!(port, 0);
        assert_eq!(servers.owner_of(server_id).as_deref(), Some("ext"));
        assert!(servers.is_registered(server_id));

        let raw = round_trip(&servers, server_id, port, &mut rx);
        assert!(raw.starts_with("HTTP/1.1 200 OK"), "response was {raw:?}");
        assert!(raw.contains("content-type: text/html; charset=utf-8"));
        assert!(raw.contains("<h1>done</h1>"));

        servers.close(server_id).expect("close");
        assert!(!servers.is_registered(server_id));
    }

    #[test]
    fn the_body_arrives_base64_encoded() {
        let servers = HttpServers::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (server_id, port) = servers.listen(None, 0, "127.0.0.1", tx).expect("listen");
        let mut client = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        client
            .write_all(
                b"POST /submit HTTP/1.1\r\nHost: h\r\nConnection: close\r\nContent-Length: 2\r\n\r\nhi",
            )
            .expect("write");

        let descriptor = match rx.blocking_recv() {
            Some(HttpEvent::Request(descriptor)) => descriptor,
            other => panic!("expected a request event, got {other:?}"),
        };
        let parsed: serde_json::Value = serde_json::from_str(&descriptor).expect("descriptor");
        assert_eq!(parsed["method"], "POST");
        assert_eq!(parsed["body"], "aGk=");
        let request_id = parsed["requestId"].as_u64().expect("request id");
        servers
            .respond(
                request_id,
                HttpResponse {
                    status: 204,
                    headers: Vec::new(),
                    body: Vec::new(),
                },
            )
            .expect("respond");
        let raw = read_response(&mut client);
        assert!(raw.starts_with("HTTP/1.1 204"), "response was {raw:?}");
        servers.close(server_id).expect("close");
    }

    #[test]
    fn closing_a_listener_reports_closed_and_releases_the_port() {
        let servers = HttpServers::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (server_id, port) = servers.listen(None, 0, "127.0.0.1", tx).expect("listen");
        servers.close(server_id).expect("close");
        assert!(matches!(rx.blocking_recv(), Some(HttpEvent::Closed)));

        // The listener is what owned the port, and `close` joined the
        // thread holding it, so the port stops accepting. (Rebinding the
        // same port would be a stronger statement, but it is a kernel
        // property with a second test's ephemeral `bind(0)` free to claim
        // the number in between — refusing connections is the part this
        // code is actually responsible for.)
        let mut freed = false;
        for _ in 0..40 {
            if matches!(
                TcpStream::connect(("127.0.0.1", port)),
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused
            ) {
                freed = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(freed, "port {port} still accepts connections after close");
    }

    #[test]
    fn binding_a_port_twice_is_eaddrinuse() {
        let servers = HttpServers::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (_, port) = servers.listen(None, 0, "127.0.0.1", tx).expect("listen");
        let (other_tx, _other_rx) = tokio::sync::mpsc::unbounded_channel();
        let error = servers
            .listen(None, port, "127.0.0.1", other_tx)
            .expect_err("second bind must fail");
        assert_eq!(error.code, "EADDRINUSE");
    }

    #[test]
    fn responding_to_an_unknown_request_is_a_named_error() {
        let servers = HttpServers::new();
        let error = servers
            .respond(
                999,
                HttpResponse {
                    status: 200,
                    headers: Vec::new(),
                    body: Vec::new(),
                },
            )
            .expect_err("unknown request");
        assert_eq!(error.code, "ERR_PI_HTTP_UNKNOWN_REQUEST");
        let error = servers.close(999).expect_err("unknown server");
        assert_eq!(error.code, "ERR_PI_HTTP_UNKNOWN_SERVER");
    }

    #[test]
    fn closing_a_listener_wakes_a_handler_that_never_answered() {
        let servers = HttpServers::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (server_id, port) = servers.listen(None, 0, "127.0.0.1", tx).expect("listen");
        let mut client = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        client
            .write_all(b"GET /never HTTP/1.1\r\nHost: h\r\nConnection: close\r\n\r\n")
            .expect("write");
        let Some(HttpEvent::Request(_)) = rx.blocking_recv() else {
            panic!("expected a request event");
        };
        // `close` must not wait `RESPONSE_TIMEOUT` for the handler.
        let started = std::time::Instant::now();
        servers.close(server_id).expect("close");
        assert!(
            started.elapsed() < CLOSE_GRACE,
            "close waited {:?}",
            started.elapsed()
        );
        let raw = read_response(&mut client);
        assert!(raw.starts_with("HTTP/1.1 504"), "response was {raw:?}");
    }

    #[test]
    fn bind_addr_brackets_ipv6_and_defaults_to_every_interface() {
        assert_eq!(bind_addr("", 8080), "0.0.0.0:8080");
        assert_eq!(bind_addr("127.0.0.1", 80), "127.0.0.1:80");
        assert_eq!(bind_addr("::1", 80), "[::1]:80");
        assert_eq!(bind_addr("[::1]", 80), "[::1]:80");
        assert!(resolves("127.0.0.1", 0));
    }

    #[test]
    fn a_body_over_the_limit_is_refused_with_413() {
        let servers = HttpServers::new();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (server_id, port) = servers.listen(None, 0, "127.0.0.1", tx).expect("listen");
        let mut client = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        let declared = MAX_REQUEST_BODY_BYTES + 1;
        client
            .write_all(
                format!(
                    "POST /big HTTP/1.1\r\nHost: h\r\nConnection: close\r\nContent-Length: {declared}\r\n\r\n"
                )
                .as_bytes(),
            )
            .expect("write");
        let raw = read_response(&mut client);
        assert!(raw.starts_with("HTTP/1.1 413"), "response was {raw:?}");
        servers.close(server_id).expect("close");
    }
}
