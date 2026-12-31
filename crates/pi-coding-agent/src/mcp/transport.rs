//! MCP transports: stdio (newline-delimited JSON-RPC over a child process)
//! and streamable HTTP (POST + SSE). Port of
//! `packages/mcp/src/transports/{stdio,streamable-http}.ts`.
//!
//! A transport delivers what it receives as [`TransportEvent`]s on the
//! channel it was created with; the client correlates responses.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::protocol::{codes, McpError};

/// Largest JSON-RPC message accepted from a server.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 64 * 1024;
const MAX_ERROR_BODY_BYTES: usize = 8 * 1024;
const ERROR_MESSAGE_BODY_CHARS: usize = 500;
/// How long a stdio server gets to exit after stdin closes.
const STDIN_CLOSE_GRACE: Duration = Duration::from_millis(500);
/// How long it gets after SIGTERM before SIGKILL.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const RECONNECT_INITIAL_DELAY_MS: u64 = 1_000;
const RECONNECT_MAX_DELAY_MS: u64 = 30_000;
const RECONNECT_MAX_RETRIES: u32 = 5;

/// What a transport reports to its client.
#[derive(Debug)]
pub enum TransportEvent {
    /// A JSON value received from the server (not yet classified).
    Message(Value),
    /// A transport-level problem that did not close the connection.
    Error(String),
    /// The connection closed.
    Closed,
}

/// Sender half handed to a transport.
pub type EventSender = mpsc::UnboundedSender<TransportEvent>;

/// A connection to one MCP server.
#[async_trait]
pub trait Transport: Send + Sync {
    /// Send one JSON-RPC message.
    async fn send(&self, message: Value) -> Result<(), McpError>;
    /// Close the connection (idempotent).
    async fn close(&self);
    /// The negotiated protocol version, for transports that send it.
    fn set_protocol_version(&self, _version: &str) {}
    /// Recent stderr of a stdio server.
    fn stderr_tail(&self) -> Option<String> {
        None
    }
}

/// Supplies bearer tokens to the HTTP transport and may refresh them after
/// a 401 (upstream `AuthProvider`).
#[async_trait]
pub trait AuthProvider: Send + Sync {
    /// Token for the next request.
    async fn token(&self) -> Option<String>;
    /// Called once per request after a 401 (or a 403 asking for more
    /// scope). `Ok` retries the request with whatever token is current.
    async fn on_unauthorized(
        &self,
        www_authenticate: Option<&str>,
        token: Option<&str>,
    ) -> Result<(), McpError>;
}

// ---------------------------------------------------------------------------
// stdio
// ---------------------------------------------------------------------------

/// How to start a stdio server.
#[derive(Debug, Clone)]
pub struct StdioOptions {
    /// Executable.
    pub command: String,
    /// Arguments.
    pub args: Vec<String>,
    /// Working directory.
    pub cwd: PathBuf,
    /// Extra environment (inherits the process environment).
    pub env: Vec<(String, String)>,
}

/// A stdio server: newline-delimited JSON-RPC on stdin / stdout.
pub struct StdioTransport {
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    child: tokio::sync::Mutex<Option<Child>>,
    pid: Option<u32>,
    stderr: Arc<parking_lot::Mutex<String>>,
    closed: AtomicBool,
}

impl StdioTransport {
    /// Spawn the server. Its own process group (unix) lets `close` reach
    /// wrappers like `npx` / `uvx` and the server they start.
    pub fn start(options: &StdioOptions, events: EventSender) -> Result<Self, McpError> {
        let mut command = Command::new(&options.command);
        command
            .args(&options.args)
            .current_dir(&options.cwd)
            .envs(options.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn().map_err(|err| {
            McpError::Other(format!("failed to start `{}`: {err}", options.command))
        })?;
        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let stderr = Arc::new(parking_lot::Mutex::new(String::new()));

        if let Some(stdout) = stdout {
            let events = events.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout);
                let mut line = Vec::new();
                loop {
                    line.clear();
                    match reader.read_until(b'\n', &mut line).await {
                        Ok(0) => break,
                        Ok(_) => {
                            if line.len() > MAX_MESSAGE_BYTES {
                                let _ = events.send(TransportEvent::Error(format!(
                                    "MCP stdio message exceeds {MAX_MESSAGE_BYTES} bytes"
                                )));
                                continue;
                            }
                            let text = String::from_utf8_lossy(&line);
                            let text = text.trim();
                            if text.is_empty() {
                                continue;
                            }
                            match serde_json::from_str::<Value>(text) {
                                Ok(value) => {
                                    let _ = events.send(TransportEvent::Message(value));
                                }
                                Err(err) => {
                                    let _ = events.send(TransportEvent::Error(format!(
                                        "invalid JSON from MCP stdio server: {err}"
                                    )));
                                }
                            }
                        }
                        Err(err) => {
                            let _ = events.send(TransportEvent::Error(err.to_string()));
                            break;
                        }
                    }
                }
                let _ = events.send(TransportEvent::Closed);
            });
        }
        if let Some(mut pipe) = stderr_pipe {
            let tail = stderr.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = pipe.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let mut tail = tail.lock();
                    tail.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if tail.len() > MAX_STDERR_BYTES {
                        let mut cut = tail.len() - MAX_STDERR_BYTES;
                        while !tail.is_char_boundary(cut) {
                            cut += 1;
                        }
                        tail.drain(..cut);
                    }
                }
            });
        }
        Ok(Self {
            stdin: tokio::sync::Mutex::new(stdin),
            child: tokio::sync::Mutex::new(Some(child)),
            pid,
            stderr,
            closed: AtomicBool::new(false),
        })
    }

    fn signal_group(&self, kill: bool) {
        #[cfg(unix)]
        if let Some(pid) = self.pid.and_then(|pid| i32::try_from(pid).ok()) {
            use nix::sys::signal::{killpg, Signal};
            use nix::unistd::Pid;
            let signal = if kill {
                Signal::SIGKILL
            } else {
                Signal::SIGTERM
            };
            let _ = killpg(Pid::from_raw(pid), signal);
        }
        #[cfg(not(unix))]
        let _ = kill;
    }
}

#[async_trait]
impl Transport for StdioTransport {
    async fn send(&self, message: Value) -> Result<(), McpError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(McpError::Closed);
        }
        let mut guard = self.stdin.lock().await;
        let stdin = guard.as_mut().ok_or(McpError::Closed)?;
        let mut payload =
            serde_json::to_vec(&message).map_err(|e| McpError::Other(e.to_string()))?;
        payload.push(b'\n');
        stdin
            .write_all(&payload)
            .await
            .map_err(|_| McpError::Closed)?;
        stdin.flush().await.map_err(|_| McpError::Closed)?;
        Ok(())
    }

    /// Shutdown per the spec: close stdin and let the server exit, then
    /// SIGTERM, then SIGKILL. The process group is signalled afterwards so
    /// children that ignored stdin do not outlive the server.
    async fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.stdin.lock().await.take();
        let Some(mut child) = self.child.lock().await.take() else {
            return;
        };
        if tokio::time::timeout(STDIN_CLOSE_GRACE, child.wait())
            .await
            .is_err()
        {
            self.signal_group(false);
            #[cfg(not(unix))]
            let _ = child.start_kill();
            if tokio::time::timeout(CLOSE_TIMEOUT, child.wait())
                .await
                .is_err()
            {
                self.signal_group(true);
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
        }
        self.signal_group(false);
    }

    fn stderr_tail(&self) -> Option<String> {
        let tail = self.stderr.lock();
        let trimmed = tail.trim();
        (!trimmed.is_empty()).then(|| {
            let chars: Vec<char> = trimmed.chars().collect();
            let start = chars.len().saturating_sub(2_000);
            chars[start..].iter().collect()
        })
    }
}

// ---------------------------------------------------------------------------
// streamable HTTP
// ---------------------------------------------------------------------------

/// How to reach a streamable HTTP server.
pub struct HttpOptions {
    /// Endpoint URL.
    pub url: String,
    /// Extra headers (already resolved).
    pub headers: Vec<(String, String)>,
    /// Bearer token source.
    pub auth: Option<Arc<dyn AuthProvider>>,
}

struct HttpInner {
    url: String,
    headers: Vec<(String, String)>,
    client: reqwest::Client,
    auth: Option<Arc<dyn AuthProvider>>,
    session_id: parking_lot::Mutex<Option<String>>,
    protocol_version: parking_lot::Mutex<Option<String>>,
    last_token: parking_lot::Mutex<Option<String>>,
    events: EventSender,
    cancel: CancellationToken,
    get_stream_started: AtomicBool,
    closed: AtomicBool,
}

/// The streamable HTTP transport.
pub struct HttpTransport {
    inner: Arc<HttpInner>,
}

#[derive(Default)]
struct StreamCursor {
    last_event_id: Option<String>,
    retry_ms: Option<u64>,
    received: bool,
}

fn needs_authorization(response: &reqwest::Response) -> bool {
    match response.status().as_u16() {
        401 => true,
        403 => response
            .headers()
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|value| {
                let lower = value.to_ascii_lowercase();
                lower.contains("error=\"insufficient_scope\"")
                    || lower.contains("error=insufficient_scope")
            }),
        _ => false,
    }
}

fn content_type(response: &reqwest::Response) -> Option<String> {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|v| v.trim().to_ascii_lowercase())
}

fn network_error(err: reqwest::Error) -> McpError {
    let mut message = err.to_string();
    let mut source = std::error::Error::source(&err);
    while let Some(inner) = source {
        message.push_str(": ");
        message.push_str(&inner.to_string());
        source = inner.source();
    }
    McpError::Network(message)
}

impl HttpTransport {
    /// Create the transport. Nothing is sent until the first message.
    pub fn new(options: HttpOptions, events: EventSender) -> Result<Self, McpError> {
        let client = reqwest::Client::builder()
            .build()
            .map_err(|err| McpError::Other(err.to_string()))?;
        Ok(Self {
            inner: Arc::new(HttpInner {
                url: options.url,
                headers: options.headers,
                client,
                auth: options.auth,
                session_id: parking_lot::Mutex::new(None),
                protocol_version: parking_lot::Mutex::new(None),
                last_token: parking_lot::Mutex::new(None),
                events,
                cancel: CancellationToken::new(),
                get_stream_started: AtomicBool::new(false),
                closed: AtomicBool::new(false),
            }),
        })
    }
}

impl HttpInner {
    fn build_headers(
        &self,
        extra: &[(&str, String)],
        token: Option<&str>,
    ) -> reqwest::header::HeaderMap {
        use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
        let mut headers = HeaderMap::new();
        let mut set = |name: &str, value: &str| {
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                headers.insert(name, value);
            }
        };
        for (name, value) in &self.headers {
            set(name, value);
        }
        for (name, value) in extra {
            set(name, value);
        }
        if let Some(session) = self.session_id.lock().clone() {
            set("mcp-session-id", &session);
        }
        if let Some(version) = self.protocol_version.lock().clone() {
            set("mcp-protocol-version", &version);
        }
        if let Some(token) = token {
            set("authorization", &format!("Bearer {token}"));
        }
        headers
    }

    /// Fetch with auth headers. A 401 (or a 403 asking for more scope) is
    /// handed to the auth provider once, then the request is retried.
    async fn authorized_fetch(
        &self,
        method: reqwest::Method,
        extra: &[(&str, String)],
        body: Option<Vec<u8>>,
    ) -> Result<reqwest::Response, McpError> {
        for attempt in 0.. {
            let token = match &self.auth {
                Some(auth) => auth.token().await,
                None => None,
            };
            *self.last_token.lock() = token.clone();
            let mut request = self
                .client
                .request(method.clone(), &self.url)
                .headers(self.build_headers(extra, token.as_deref()));
            if let Some(body) = &body {
                request = request.body(body.clone());
            }
            let response = tokio::select! {
                response = request.send() => response.map_err(network_error)?,
                _ = self.cancel.cancelled() => return Err(McpError::Closed),
            };
            let Some(auth) = self.auth.as_ref() else {
                return Ok(response);
            };
            if attempt > 0 || !needs_authorization(&response) {
                return Ok(response);
            }
            let www = response
                .headers()
                .get("www-authenticate")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            drop(response);
            auth.on_unauthorized(www.as_deref(), token.as_deref())
                .await?;
        }
        unreachable!("the loop returns")
    }

    async fn check_response(
        &self,
        response: reqwest::Response,
    ) -> Result<reqwest::Response, McpError> {
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status().as_u16();
        let www = response
            .headers()
            .get("www-authenticate")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let mut body = response.text().await.unwrap_or_default();
        if body.len() > MAX_ERROR_BODY_BYTES {
            let mut cut = MAX_ERROR_BODY_BYTES;
            while !body.is_char_boundary(cut) {
                cut -= 1;
            }
            body.truncate(cut);
        }
        if status == 401 {
            return Err(McpError::AuthRequired {
                www_authenticate: www,
            });
        }
        if status == 404 && self.session_id.lock().is_some() {
            return Err(McpError::SessionExpired);
        }
        let text = body.trim();
        let snippet: String = if text.chars().count() > ERROR_MESSAGE_BODY_CHARS {
            let head: String = text.chars().take(ERROR_MESSAGE_BODY_CHARS - 3).collect();
            format!("{head}...")
        } else {
            text.to_string()
        };
        Err(McpError::Http {
            status,
            message: if snippet.is_empty() {
                format!("MCP HTTP request failed with status {status}")
            } else {
                format!("MCP HTTP request failed with status {status}: {snippet}")
            },
        })
    }

    fn capture_session(&self, response: &reqwest::Response) {
        if let Some(session) = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            if !session.is_empty() {
                *self.session_id.lock() = Some(session.to_string());
            }
        }
    }

    fn emit(&self, message: Value) {
        let _ = self.events.send(TransportEvent::Message(message));
    }

    fn emit_error(&self, message: String) {
        let _ = self.events.send(TransportEvent::Error(message));
    }

    /// Consume an SSE body, emitting JSON-RPC messages. Returns the ids of
    /// responses seen (so a response stream knows whether it was answered).
    async fn consume_sse(
        &self,
        response: reqwest::Response,
        cursor: &mut StreamCursor,
        answered: &mut (dyn FnMut(&Value) + Send),
    ) -> Result<(), McpError> {
        let mut stream = response.bytes_stream();
        let mut buffered: Vec<u8> = Vec::new();
        let mut event_name: Option<String> = None;
        let mut data_lines: Vec<String> = Vec::new();
        let mut data_bytes = 0usize;

        let mut dispatch = |event_name: &mut Option<String>,
                            data_lines: &mut Vec<String>,
                            data_bytes: &mut usize,
                            cursor: &mut StreamCursor| {
            if data_lines.is_empty() {
                *event_name = None;
                return;
            }
            let data = data_lines.join("\n");
            data_lines.clear();
            *data_bytes = 0;
            cursor.received = true;
            let name = event_name.take();
            if data.trim().is_empty() || name.as_deref().is_some_and(|n| n != "message") {
                return;
            }
            match serde_json::from_str::<Value>(&data) {
                Ok(value) => {
                    answered(&value);
                    self.emit(value);
                }
                Err(err) => self.emit_error(format!("invalid JSON in MCP SSE event: {err}")),
            }
        };

        let mut process_line = |raw: &[u8],
                                event_name: &mut Option<String>,
                                data_lines: &mut Vec<String>,
                                data_bytes: &mut usize,
                                cursor: &mut StreamCursor|
         -> Result<(), McpError> {
            let line = String::from_utf8_lossy(raw);
            let line = line.strip_suffix('\r').unwrap_or(&line);
            if line.is_empty() {
                dispatch(event_name, data_lines, data_bytes, cursor);
                return Ok(());
            }
            if line.starts_with(':') {
                return Ok(());
            }
            let (field, value) = match line.find(':') {
                Some(index) => {
                    let value = &line[index + 1..];
                    (&line[..index], value.strip_prefix(' ').unwrap_or(value))
                }
                None => (line, ""),
            };
            match field {
                "data" => {
                    *data_bytes += value.len() + usize::from(!data_lines.is_empty());
                    if *data_bytes > MAX_MESSAGE_BYTES {
                        return Err(McpError::Other(format!(
                            "MCP SSE event exceeds {MAX_MESSAGE_BYTES} bytes"
                        )));
                    }
                    data_lines.push(value.to_string());
                }
                "event" => *event_name = Some(value.to_string()),
                "id" if !value.contains('\0') => cursor.last_event_id = Some(value.to_string()),
                "retry" => {
                    if let Ok(ms) = value.parse::<u64>() {
                        cursor.retry_ms = Some(ms);
                    }
                }
                _ => {}
            }
            Ok(())
        };

        loop {
            let chunk = tokio::select! {
                chunk = stream.next() => chunk,
                _ = self.cancel.cancelled() => return Ok(()),
            };
            let Some(chunk) = chunk else { break };
            let chunk = chunk.map_err(network_error)?;
            buffered.extend_from_slice(&chunk);
            while let Some(newline) = buffered.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buffered.drain(..=newline).collect();
                process_line(
                    &line[..line.len() - 1],
                    &mut event_name,
                    &mut data_lines,
                    &mut data_bytes,
                    cursor,
                )?;
            }
            if buffered.len() > MAX_MESSAGE_BYTES {
                return Err(McpError::Other(format!(
                    "MCP SSE event exceeds {MAX_MESSAGE_BYTES} bytes"
                )));
            }
        }
        if !buffered.is_empty() {
            let rest = std::mem::take(&mut buffered);
            process_line(
                &rest,
                &mut event_name,
                &mut data_lines,
                &mut data_bytes,
                cursor,
            )?;
        }
        dispatch(&mut event_name, &mut data_lines, &mut data_bytes, cursor);
        Ok(())
    }

    /// Open a GET SSE stream. `None` when the server answers 405.
    async fn open_sse_stream(
        &self,
        last_event_id: Option<&str>,
    ) -> Result<Option<reqwest::Response>, McpError> {
        let mut extra = vec![("accept", "text/event-stream".to_string())];
        if let Some(id) = last_event_id {
            extra.push(("last-event-id", id.to_string()));
        }
        let response = self
            .authorized_fetch(reqwest::Method::GET, &extra, None)
            .await?;
        if response.status().as_u16() == 405 {
            return Ok(None);
        }
        let response = self.check_response(response).await?;
        self.capture_session(&response);
        if content_type(&response).as_deref() != Some("text/event-stream") {
            return Err(McpError::Http {
                status: response.status().as_u16(),
                message: format!(
                    "Unsupported MCP GET response content type: {}",
                    content_type(&response).unwrap_or_else(|| "missing".to_string())
                ),
            });
        }
        Ok(Some(response))
    }

    fn reconnect_delay(attempt: u32, server_delay: Option<u64>) -> Duration {
        let ms = server_delay.unwrap_or_else(|| {
            RECONNECT_INITIAL_DELAY_MS
                .saturating_mul(1u64 << attempt.min(16))
                .min(RECONNECT_MAX_DELAY_MS)
        });
        Duration::from_millis(ms)
    }

    fn is_retryable(error: &McpError) -> bool {
        match error {
            McpError::Http { status, .. } => *status == 408 || *status == 429 || *status >= 500,
            McpError::Network(_) => true,
            _ => false,
        }
    }

    /// Returns false when the transport closed while waiting.
    async fn sleep(&self, delay: Duration) -> bool {
        tokio::select! {
            _ = tokio::time::sleep(delay) => true,
            _ = self.cancel.cancelled() => false,
        }
    }

    /// Read the SSE stream answering one request; resume it with
    /// `Last-Event-ID` when it breaks before the response arrived.
    async fn consume_response_stream(self: Arc<Self>, response: reqwest::Response, id: Value) {
        let mut cursor = StreamCursor::default();
        let mut answered = false;
        let mut response = Some(response);
        let mut failure: Option<McpError> = None;
        let mut attempt = 0u32;
        loop {
            if let Some(body) = response.take() {
                let mut seen = |message: &Value| {
                    if message.get("id") == Some(&id)
                        && (message.get("result").is_some() || message.get("error").is_some())
                    {
                        answered = true;
                    }
                };
                failure = self.consume_sse(body, &mut cursor, &mut seen).await.err();
            }
            if answered || self.closed.load(Ordering::SeqCst) {
                return;
            }
            if failure.as_ref().is_some_and(|f| !Self::is_retryable(f)) {
                break;
            }
            if cursor.last_event_id.is_none() || attempt >= RECONNECT_MAX_RETRIES {
                break;
            }
            if cursor.received {
                attempt = 0;
            }
            cursor.received = false;
            let delay = Self::reconnect_delay(attempt, cursor.retry_ms);
            attempt += 1;
            if !self.sleep(delay).await {
                return;
            }
            match self.open_sse_stream(cursor.last_event_id.as_deref()).await {
                Ok(stream) => {
                    failure = None;
                    response = stream;
                    if response.is_none() {
                        break;
                    }
                }
                Err(err) => {
                    let retry = Self::is_retryable(&err);
                    failure = Some(err);
                    if !retry {
                        break;
                    }
                }
            }
        }
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let reason = failure
            .map(|f| f.to_string())
            .unwrap_or_else(|| "stream ended without a response".to_string());
        self.emit(serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": codes::INTERNAL_ERROR,
                "message": format!("MCP response stream failed: {reason}"),
            },
        }));
    }

    /// Keep the server-to-client stream open, reconnecting with backoff.
    async fn run_get_stream(self: Arc<Self>) {
        let mut cursor = StreamCursor::default();
        let mut attempt = 0u32;
        while !self.closed.load(Ordering::SeqCst) {
            match self.open_sse_stream(cursor.last_event_id.as_deref()).await {
                Ok(None) => return,
                Ok(Some(stream)) => {
                    let opened = std::time::Instant::now();
                    let result = self.consume_sse(stream, &mut cursor, &mut |_| {}).await;
                    if let Err(err) = result {
                        if !Self::is_retryable(&err) {
                            self.emit_error(err.to_string());
                            return;
                        }
                    }
                    if cursor.received
                        || opened.elapsed() > Duration::from_millis(RECONNECT_MAX_DELAY_MS)
                    {
                        attempt = 0;
                    }
                }
                Err(err) => {
                    if self.closed.load(Ordering::SeqCst) {
                        return;
                    }
                    if !Self::is_retryable(&err) {
                        self.emit_error(err.to_string());
                        return;
                    }
                }
            }
            cursor.received = false;
            if attempt >= RECONNECT_MAX_RETRIES {
                self.emit_error(
                    "MCP server-to-client stream dropped and could not be reopened".to_string(),
                );
                return;
            }
            let delay = Self::reconnect_delay(attempt, cursor.retry_ms);
            attempt += 1;
            if !self.sleep(delay).await {
                return;
            }
        }
    }
}

#[async_trait]
impl Transport for HttpTransport {
    async fn send(&self, message: Value) -> Result<(), McpError> {
        let inner = &self.inner;
        if inner.closed.load(Ordering::SeqCst) {
            return Err(McpError::Closed);
        }
        let body = serde_json::to_vec(&message).map_err(|e| McpError::Other(e.to_string()))?;
        let extra = [
            ("accept", "application/json, text/event-stream".to_string()),
            ("content-type", "application/json".to_string()),
        ];
        let response = inner
            .authorized_fetch(reqwest::Method::POST, &extra, Some(body))
            .await?;
        let response = inner.check_response(response).await?;
        inner.capture_session(&response);

        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id").cloned();
        let (Some(method), Some(id)) = (method, id) else {
            // Notifications and responses are acknowledged without a reply.
            drop(response);
            if method == Some("notifications/initialized")
                && !inner.get_stream_started.swap(true, Ordering::SeqCst)
            {
                tokio::spawn(inner.clone().run_get_stream());
            }
            return Ok(());
        };
        let status = response.status().as_u16();
        if status == 202 || status == 204 {
            return Err(McpError::Http {
                status,
                message: format!("MCP server accepted request {method} without a response"),
            });
        }
        match content_type(&response).as_deref() {
            Some("application/json") => {
                let body: Value = response.json().await.map_err(network_error)?;
                match body {
                    Value::Array(items) => items.into_iter().for_each(|item| inner.emit(item)),
                    other => inner.emit(other),
                }
                Ok(())
            }
            Some("text/event-stream") => {
                tokio::spawn(inner.clone().consume_response_stream(response, id));
                Ok(())
            }
            other => Err(McpError::Http {
                status,
                message: format!(
                    "Unsupported MCP response content type: {}",
                    other.unwrap_or("missing")
                ),
            }),
        }
    }

    async fn close(&self) {
        let inner = &self.inner;
        if inner.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        inner.cancel.cancel();
        if inner.session_id.lock().is_some() {
            // Best effort; reuses the last token instead of refreshing.
            let token = inner.last_token.lock().clone();
            let request = inner
                .client
                .delete(&inner.url)
                .headers(inner.build_headers(&[], token.as_deref()))
                .timeout(Duration::from_secs(1));
            let _ = request.send().await;
        }
        let _ = inner.events.send(TransportEvent::Closed);
    }

    fn set_protocol_version(&self, version: &str) {
        *self.inner.protocol_version.lock() = Some(version.to_string());
    }
}
