//! Codex Responses over WebSocket — the `websocket` / `auto` transport of
//! `packages/ai/src/api/openai-codex-responses.ts`.
//!
//! One request is one connection: connect, send a single
//! `{"type":"response.create", ...body}` text frame, then read text frames
//! until `response.completed` / `response.done` / `response.incomplete`. Each
//! frame is one Responses event, the same JSON an SSE `data:` line carries, so
//! the frames are re-framed as SSE bytes and fed to the existing
//! [`super::openai_responses::parse_sse`] instead of growing a second event
//! parser.
//!
//! The socket is `tungstenite` (blocking, already a workspace dependency with
//! `rustls` roots), driven from a `spawn_blocking` thread that forwards frames
//! over a channel. The socket gets a short read timeout so the thread notices
//! when the stream was dropped and closes the connection.
//!
//! # Deliberate differences from the TypeScript implementation
//!
//! * **No connection cache and no `previous_response_id` continuation.**
//!   Upstream's `websocket-cached` transport keeps one socket per session and
//!   sends only the input delta. That needs the response items converted back
//!   into request input; this port sends the full context on every request, so
//!   `websocket-cached` behaves like `websocket`.
//! * **No HTTP proxy.** `tungstenite` connects directly, so `auto` skips the
//!   WebSocket when a proxy is configured and goes straight to SSE.

use std::collections::{BTreeMap, HashSet};
use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use serde_json::Value;
use tokio::sync::mpsc;
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Error as WsError, Message};

use crate::types::StreamError;

/// Error `code` the backend sends when the account has too many sockets open.
pub(crate) const CONNECTION_LIMIT_CODE: &str = "websocket_connection_limit_reached";

/// `OpenAI-Beta` value that enables the WebSocket protocol.
const OPENAI_BETA_RESPONSES_WEBSOCKETS: &str = "responses_websockets=2026-02-06";

/// How often the reader thread wakes up to check whether it was abandoned.
const READ_POLL: Duration = Duration::from_millis(250);

/// Sessions whose WebSocket failed before streaming started; they use SSE for
/// the rest of the process (upstream `websocketSseFallbackSessions`).
static SSE_FALLBACK_SESSIONS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Whether `session` already fell back to SSE.
pub(crate) fn sse_fallback_active(session: Option<&str>) -> bool {
    let Some(session) = session else {
        return false;
    };
    let guard = SSE_FALLBACK_SESSIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .as_ref()
        .is_some_and(|sessions| sessions.contains(session))
}

/// Remember that `session` must use SSE from now on.
pub(crate) fn record_sse_fallback(session: Option<&str>) {
    let Some(session) = session else {
        return;
    };
    let mut guard = SSE_FALLBACK_SESSIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .get_or_insert_with(HashSet::new)
        .insert(session.to_string());
}

/// Forget the fallback record for `session`, or for every session (upstream
/// `resetOpenAICodexWebSocketDebugStats`, a debug/test hook).
#[cfg(test)]
pub fn reset_sse_fallback(session: Option<&str>) {
    let mut guard = SSE_FALLBACK_SESSIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match (session, guard.as_mut()) {
        (Some(session), Some(sessions)) => {
            sessions.remove(session);
        }
        (None, _) => *guard = None,
        _ => {}
    }
}

/// `wss://` / `ws://` form of an HTTP(S) URL (upstream `resolveCodexWebSocketUrl`).
pub(crate) fn websocket_url(http_url: &str) -> String {
    if let Some(rest) = http_url.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = http_url.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        http_url.to_string()
    }
}

/// A UUIDv7-shaped request id, for requests that have no session id.
pub(crate) fn request_id() -> String {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0);
    let mut random = [0u8; 10];
    let _ = getrandom::getrandom(&mut random);
    let mut bytes = [0u8; 16];
    bytes[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
    bytes[6..].copy_from_slice(&random);
    bytes[6] = (bytes[6] & 0x0f) | 0x70;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Headers for the upgrade request: the SSE defaults minus `accept` /
/// `content-type`, with the WebSocket beta flag and the request id in place of
/// the SSE session headers (upstream `buildWebSocketHeaders`).
///
/// Layers apply in order, later ones winning and `None` removing: defaults,
/// provider attribution, caller headers; then the credentials and ids.
pub(crate) fn upgrade_headers(
    attribution: Vec<(&'static str, String)>,
    caller: &crate::types::ProviderHeaders,
    token: &str,
    account_id: &str,
    request_id: &str,
) -> Vec<(String, String)> {
    let mut headers: BTreeMap<String, (String, String)> = BTreeMap::new();
    fn set(headers: &mut BTreeMap<String, (String, String)>, name: &str, value: String) {
        headers.insert(name.to_ascii_lowercase(), (name.to_string(), value));
    }
    set(&mut headers, "originator", "pi".to_string());
    set(
        &mut headers,
        "User-Agent",
        crate::utils::pi_user_agent::get_pi_user_agent(),
    );
    for (name, value) in attribution {
        set(&mut headers, name, value);
    }
    for (name, value) in caller {
        match value {
            Some(value) => set(&mut headers, name, value.clone()),
            None => {
                headers.remove(&name.to_ascii_lowercase());
            }
        }
    }
    set(&mut headers, "Authorization", format!("Bearer {token}"));
    set(&mut headers, "chatgpt-account-id", account_id.to_string());
    for name in ["accept", "content-type", "openai-beta"] {
        headers.remove(name);
    }
    set(
        &mut headers,
        "OpenAI-Beta",
        OPENAI_BETA_RESPONSES_WEBSOCKETS.to_string(),
    );
    set(&mut headers, "x-client-request-id", request_id.to_string());
    set(&mut headers, "session-id", request_id.to_string());
    headers.into_values().collect()
}

/// What the reader thread reports.
#[derive(Debug)]
enum Item {
    /// One text frame (a Responses event).
    Frame(String),
    /// The socket closed (code and reason, when the peer sent them) without a
    /// completion event having been seen.
    Closed(Option<(u16, String)>),
    /// Connect, handshake, send or read failure.
    Failed(String),
}

/// Stops the reader thread when dropped.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn is_completion(frame: &str) -> bool {
    serde_json::from_str::<Value>(frame)
        .ok()
        .and_then(|event| {
            event
                .get("type")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .is_some_and(|kind| {
            matches!(
                kind.as_str(),
                "response.completed" | "response.done" | "response.incomplete"
            )
        })
}

fn connect(
    url: &str,
    headers: &[(String, String)],
    connect_timeout: Duration,
) -> Result<tungstenite::WebSocket<MaybeTlsStream<TcpStream>>, String> {
    let mut request = url
        .into_client_request()
        .map_err(|error| error.to_string())?;
    for (name, value) in headers {
        let name = tungstenite::http::HeaderName::from_bytes(name.as_bytes())
            .map_err(|error| error.to_string())?;
        let value =
            tungstenite::http::HeaderValue::from_str(value).map_err(|error| error.to_string())?;
        request.headers_mut().insert(name, value);
    }
    let uri = request.uri().clone();
    let host = uri.host().ok_or("WebSocket URL has no host")?.to_string();
    let port = uri
        .port_u16()
        .unwrap_or(if uri.scheme_str() == Some("wss") {
            443
        } else {
            80
        });
    let address = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|error| error.to_string())?
        .collect::<Vec<_>>();
    let mut last_error = format!("could not resolve {host}");
    let mut stream = None;
    for candidate in address {
        match TcpStream::connect_timeout(&candidate, connect_timeout) {
            Ok(connected) => {
                stream = Some(connected);
                break;
            }
            Err(error) => last_error = error.to_string(),
        }
    }
    let stream = stream.ok_or_else(|| {
        if last_error.contains("timed out") {
            format!(
                "WebSocket connect timeout after {}ms",
                connect_timeout.as_millis()
            )
        } else {
            last_error
        }
    })?;
    let _ = stream.set_nodelay(true);
    // The handshake must not hang on a silent peer either.
    let _ = stream.set_read_timeout(Some(connect_timeout));
    let _ = stream.set_write_timeout(Some(connect_timeout));
    let (socket, _response) =
        tungstenite::client_tls(request, stream).map_err(|error| error.to_string())?;
    match socket.get_ref() {
        MaybeTlsStream::Plain(stream) => {
            let _ = stream.set_read_timeout(Some(READ_POLL));
        }
        MaybeTlsStream::Rustls(stream) => {
            let _ = stream.sock.set_read_timeout(Some(READ_POLL));
        }
        _ => {}
    }
    Ok(socket)
}

fn reader(
    url: String,
    headers: Vec<(String, String)>,
    frame: String,
    connect_timeout: Duration,
    stop: Arc<AtomicBool>,
    tx: mpsc::UnboundedSender<Item>,
) {
    let mut socket = match connect(&url, &headers, connect_timeout) {
        Ok(socket) => socket,
        Err(message) => {
            let _ = tx.send(Item::Failed(message));
            return;
        }
    };
    if let Err(error) = socket.send(Message::text(frame)) {
        let _ = tx.send(Item::Failed(error.to_string()));
        return;
    }
    let mut completed = false;
    while !stop.load(Ordering::Relaxed) {
        let text = match socket.read() {
            Ok(Message::Text(text)) => text.to_string(),
            Ok(Message::Binary(bytes)) => match String::from_utf8(bytes.to_vec()) {
                Ok(text) => text,
                Err(_) => continue,
            },
            Ok(Message::Close(frame)) => {
                if !completed {
                    let _ = tx.send(Item::Closed(
                        frame.map(|frame| (u16::from(frame.code), frame.reason.to_string())),
                    ));
                }
                return;
            }
            Ok(_) => continue,
            Err(WsError::Io(error))
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                continue;
            }
            Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => {
                if !completed {
                    let _ = tx.send(Item::Closed(None));
                }
                return;
            }
            Err(error) => {
                if !completed {
                    let _ = tx.send(Item::Failed(error.to_string()));
                }
                return;
            }
        };
        completed = is_completion(&text);
        if tx.send(Item::Frame(text)).is_err() {
            break;
        }
        if completed {
            let _ = socket.close(None);
            // Drain the close handshake briefly; ignore the outcome.
            let _ = socket.flush();
            return;
        }
    }
    let _ = socket.close(None);
}

/// A live connection: frames come out of [`Connection::next`].
pub(crate) struct Connection {
    rx: mpsc::UnboundedReceiver<Item>,
    _stop: StopOnDrop,
    idle_timeout: Option<Duration>,
}

/// Why a connection attempt or read failed.
#[derive(Debug)]
pub(crate) enum WsFailure {
    /// Connect, handshake, transport or idle failure.
    Transport(String),
}

impl WsFailure {
    pub(crate) fn into_stream_error(self) -> StreamError {
        match self {
            WsFailure::Transport(message) => StreamError::Malformed(message),
        }
    }
}

/// Connect to `url`, send `body` as a `response.create` frame and start
/// reading.
pub(crate) fn open(
    url: &str,
    headers: Vec<(String, String)>,
    body: &Value,
    connect_timeout: Duration,
    idle_timeout: Option<Duration>,
) -> Connection {
    let mut frame = body.clone();
    if let Some(object) = frame.as_object_mut() {
        object.insert("type".to_string(), Value::String("response.create".into()));
    }
    let (tx, rx) = mpsc::unbounded_channel();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = stop.clone();
    let url = url.to_string();
    // A dedicated OS thread, not the tokio blocking pool: a socket can sit in
    // `read()` for the whole generation.
    std::thread::spawn(move || {
        reader(
            url,
            headers,
            frame.to_string(),
            connect_timeout,
            thread_stop,
            tx,
        )
    });
    Connection {
        rx,
        _stop: StopOnDrop(stop),
        idle_timeout,
    }
}

impl Connection {
    /// The next frame; `Ok(None)` after a normal completion.
    pub(crate) async fn next(&mut self) -> Result<Option<String>, WsFailure> {
        let received = match self.idle_timeout {
            Some(timeout) => tokio::time::timeout(timeout, self.rx.recv())
                .await
                .map_err(|_| {
                    WsFailure::Transport(format!(
                        "WebSocket idle timeout after {}ms",
                        timeout.as_millis()
                    ))
                })?,
            None => self.rx.recv().await,
        };
        match received {
            Some(Item::Frame(text)) => Ok(Some(text)),
            Some(Item::Closed(frame)) => {
                let detail = match frame {
                    Some((code, reason)) if reason.is_empty() => format!(" {code}"),
                    Some((code, reason)) => format!(" {code} {reason}"),
                    None => String::new(),
                };
                Err(WsFailure::Transport(format!("WebSocket closed{detail}")))
            }
            Some(Item::Failed(message)) => Err(WsFailure::Transport(message)),
            None => Ok(None),
        }
    }

    /// The remaining frames as SSE bytes for `parse_sse`. A stream that ends
    /// without `response.completed` is reported as an error by [`Self::next`].
    pub(crate) fn into_sse(
        self,
        first: Option<String>,
    ) -> impl futures::Stream<Item = Result<Bytes, StreamError>> + Send + 'static {
        futures::stream::unfold((self, first), |(mut connection, first)| async move {
            let frame = match first {
                Some(frame) => Ok(Some(frame)),
                None => connection.next().await,
            };
            match frame {
                Ok(Some(frame)) => Some((
                    Ok(Bytes::from(format!("data: {frame}\n\n"))),
                    (connection, None),
                )),
                Ok(None) => None,
                Err(failure) => Some((
                    Err(failure.into_stream_error()),
                    // Poison the state: after an error the stream ends.
                    (Connection::finished(), None),
                )),
            }
        })
    }

    fn finished() -> Self {
        let (_tx, rx) = mpsc::unbounded_channel();
        Connection {
            rx,
            _stop: StopOnDrop(Arc::new(AtomicBool::new(true))),
            idle_timeout: None,
        }
    }
}

/// Whether `frame` is the backend's "too many connections" error event.
pub(crate) fn is_connection_limit(frame: &str) -> bool {
    let Ok(event) = serde_json::from_str::<Value>(frame) else {
        return false;
    };
    if event.get("type").and_then(Value::as_str) != Some("error") {
        return false;
    }
    let code = event
        .get("code")
        .or_else(|| event.get("error").and_then(|error| error.get("code")))
        .and_then(Value::as_str);
    code == Some(CONNECTION_LIMIT_CODE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_switch_scheme() {
        assert_eq!(
            websocket_url("https://x/codex/responses"),
            "wss://x/codex/responses"
        );
        assert_eq!(websocket_url("http://127.0.0.1:1/c"), "ws://127.0.0.1:1/c");
    }

    #[test]
    fn request_ids_look_like_uuid_v7() {
        let id = request_id();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "7");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));
        assert_ne!(id, request_id());
    }

    #[test]
    fn upgrade_headers_layer_in_order() {
        let mut caller = crate::types::ProviderHeaders::new();
        caller.insert("X-Extra".into(), Some("1".into()));
        caller.insert("originator".into(), Some("custom".into()));
        caller.insert("User-Agent".into(), None);
        let headers: BTreeMap<String, String> = upgrade_headers(
            vec![("X-Attr", "a".to_string())],
            &caller,
            "tok",
            "acct",
            "rid",
        )
        .into_iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value))
        .collect();
        assert_eq!(headers["originator"], "custom");
        assert_eq!(headers["x-attr"], "a");
        assert_eq!(headers["x-extra"], "1");
        assert!(!headers.contains_key("user-agent"));
        assert_eq!(headers["authorization"], "Bearer tok");
        assert_eq!(headers["chatgpt-account-id"], "acct");
        assert_eq!(headers["openai-beta"], OPENAI_BETA_RESPONSES_WEBSOCKETS);
        assert_eq!(headers["session-id"], "rid");
        assert_eq!(headers["x-client-request-id"], "rid");
    }

    #[test]
    fn connection_limit_and_completion_frames_are_recognised() {
        assert!(is_connection_limit(
            r#"{"type":"error","error":{"code":"websocket_connection_limit_reached"}}"#
        ));
        assert!(is_connection_limit(
            r#"{"type":"error","code":"websocket_connection_limit_reached"}"#
        ));
        assert!(!is_connection_limit(r#"{"type":"error","code":"other"}"#));
        assert!(is_completion(r#"{"type":"response.completed"}"#));
        assert!(!is_completion(r#"{"type":"response.output_text.delta"}"#));
    }

    #[test]
    fn fallback_is_remembered_per_session() {
        reset_sse_fallback(None);
        assert!(!sse_fallback_active(Some("s1")));
        record_sse_fallback(Some("s1"));
        assert!(sse_fallback_active(Some("s1")));
        assert!(!sse_fallback_active(Some("s2")));
        assert!(!sse_fallback_active(None));
        reset_sse_fallback(Some("s1"));
        assert!(!sse_fallback_active(Some("s1")));
    }
}
