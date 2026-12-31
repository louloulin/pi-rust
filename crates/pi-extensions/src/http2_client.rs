//! `node:http2` — the client half.
//!
//! # The shape
//!
//! One thread per session, like [`crate::net_tcp`]'s one thread per socket:
//! the `h2` crate hands out a `SendRequest` plus a `Connection` future, and
//! the future has to be driven somewhere. The thread owns the connection,
//! accepts requests over a channel, and forwards each stream's events back
//! to JavaScript through the same direct-callback channel the `net` fragment
//! uses.
//!
//! # What is here, and what is not
//!
//! `connect` / `request` / `write` / `end` / `close` and the events
//! `connect`, `response`, `data`, `end`, `error`, `close` and `goaway` —
//! which is the surface `undici`'s HTTP/2 client drives, and the only
//! consumer in the corpus. The server half (`createServer`), the `push`
//! path, and the session-level flow-control tuning are absent: nothing in
//! the corpus serves HTTP/2, and a `settings` object that was accepted and
//! ignored would be a lie about what the connection agreed to.
//!
//! Header values cross as the `[name, value, name, value, …]` array node
//! uses for `rawHeaders`, because HTTP/2 header names may repeat and a plain
//! object would silently collapse them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// One event on its way back to JavaScript.
#[derive(Debug, Clone)]
pub(crate) enum H2Event {
    /// The session's connection is established.
    Connect,
    /// A stream received its response headers.
    Response {
        stream: u64,
        headers: Vec<(String, String)>,
        status: u16,
    },
    /// A stream received body bytes.
    Data { stream: u64, bytes: Vec<u8> },
    /// A stream's response ended.
    End { stream: u64 },
    /// A stream failed.
    Error { stream: u64, message: String },
    /// The session closed.
    Close,
    /// The peer sent `GOAWAY`.
    GoAway {
        last_stream_id: u32,
        message: String,
    },
}

/// A failure the fragment turns into node's error shape.
#[derive(Debug)]
pub(crate) struct H2Error {
    pub(crate) message: String,
    pub(crate) code: Option<&'static str>,
}

impl H2Error {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
        }
    }

    pub(crate) fn coded(message: impl Into<String>, code: &'static str) -> Self {
        Self {
            message: message.into(),
            code: Some(code),
        }
    }
}

/// What `connect` was asked for.
#[derive(Debug, Clone)]
pub(crate) struct SessionOptions {
    /// `https://host:port` or `http://host:port` — node takes the authority
    /// as a URL and reads the scheme off it.
    pub(crate) authority: String,
    pub(crate) reject_unauthorized: bool,
}

/// One live session.
struct Session {
    /// Commands into the driver thread.
    commands: tokio::sync::mpsc::UnboundedSender<SessionCommand>,
}

enum SessionCommand {
    /// Open a stream with these headers.
    Request {
        stream: u64,
        headers: Vec<(String, String)>,
        end_stream: bool,
    },
    Write {
        stream: u64,
        bytes: Vec<u8>,
    },
    End {
        stream: u64,
    },
    /// Reset one stream, which node spells `stream.close(code)`.
    Reset {
        stream: u64,
        code: u32,
    },
    Close,
}

/// Every HTTP/2 session one runtime is holding.
#[derive(Clone, Default)]
pub(crate) struct H2Registry {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    next_session: AtomicU64,
    next_stream: AtomicU64,
    sessions: Mutex<HashMap<u64, Arc<Session>>>,
}

impl H2Registry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Open a session and start its driver thread.
    ///
    /// Returns the session handle and the event receiver the fragment reads
    /// from — the same direct-callback arrangement `host_net_connect` uses,
    /// because both are a stream of events for one live object.
    pub(crate) fn connect(
        &self,
        options: &SessionOptions,
        on_event: Arc<dyn Fn(H2Event) + Send + Sync>,
    ) -> Result<u64, H2Error> {
        let url = parse_authority(&options.authority)?;
        let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel();
        let session = Arc::new(Session {
            commands: command_tx,
        });
        let handle = self.inner.next_session.fetch_add(1, Ordering::Relaxed) + 1;
        self.inner
            .sessions
            .lock()
            .expect("h2 registry lock")
            .insert(handle, session);

        let reject_unauthorized = options.reject_unauthorized;
        std::thread::Builder::new()
            .name("pi-http2-session".to_string())
            .spawn(move || {
                drive_session(url, reject_unauthorized, command_rx, on_event);
            })
            .map_err(|error| {
                H2Error::coded(
                    format!("the HTTP/2 session thread could not start: {error}"),
                    "ERR_HTTP2_SESSION_ERROR",
                )
            })?;
        Ok(handle)
    }

    /// Open a stream on a session.
    pub(crate) fn request(
        &self,
        session: u64,
        headers: Vec<(String, String)>,
        end_stream: bool,
    ) -> Result<u64, H2Error> {
        let session = self.session(session)?;
        let stream = self.inner.next_stream.fetch_add(1, Ordering::Relaxed) + 1;
        session
            .commands
            .send(SessionCommand::Request {
                stream,
                headers,
                end_stream,
            })
            .map_err(|_| H2Error::coded("the session is closed", "ERR_HTTP2_INVALID_SESSION"))?;
        Ok(stream)
    }

    pub(crate) fn write(&self, session: u64, stream: u64, bytes: Vec<u8>) -> Result<(), H2Error> {
        self.session(session)?
            .commands
            .send(SessionCommand::Write { stream, bytes })
            .map_err(|_| H2Error::coded("the session is closed", "ERR_HTTP2_INVALID_SESSION"))
    }

    pub(crate) fn end(&self, session: u64, stream: u64) -> Result<(), H2Error> {
        self.session(session)?
            .commands
            .send(SessionCommand::End { stream })
            .map_err(|_| H2Error::coded("the session is closed", "ERR_HTTP2_INVALID_SESSION"))
    }

    pub(crate) fn reset(&self, session: u64, stream: u64, code: u32) -> Result<(), H2Error> {
        self.session(session)?
            .commands
            .send(SessionCommand::Reset { stream, code })
            .map_err(|_| H2Error::coded("the session is closed", "ERR_HTTP2_INVALID_SESSION"))
    }

    pub(crate) fn close(&self, session: u64) -> Result<(), H2Error> {
        let session = self.session(session)?;
        let _ = session.commands.send(SessionCommand::Close);
        Ok(())
    }

    fn session(&self, handle: u64) -> Result<Arc<Session>, H2Error> {
        self.inner
            .sessions
            .lock()
            .expect("h2 registry lock")
            .get(&handle)
            .cloned()
            .ok_or_else(|| H2Error::coded("the session is closed", "ERR_HTTP2_INVALID_SESSION"))
    }
}

/// The authority a session was opened against.
#[derive(Debug, Clone)]
struct Authority {
    host: String,
    port: u16,
    tls: bool,
}

/// `http2.connect` takes a URL, and the scheme decides whether TLS is used.
fn parse_authority(authority: &str) -> Result<Authority, H2Error> {
    let (tls, rest) = if let Some(rest) = authority.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = authority.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err(H2Error::coded(
            format!("`{authority}` is not an absolute URL"),
            "ERR_INVALID_ARG_VALUE",
        ));
    };
    let rest = rest.trim_end_matches('/');
    // A trailing path is allowed by node and ignored for the connection.
    let host_port = rest.split('/').next().unwrap_or(rest);
    let (host, port) = match host_port.rsplit_once(':') {
        Some((host, port)) => (
            host.to_string(),
            port.parse::<u16>().map_err(|_| {
                H2Error::coded(format!("`{port}` is not a port"), "ERR_INVALID_ARG_VALUE")
            })?,
        ),
        None => (host_port.to_string(), if tls { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(H2Error::coded(
            format!("`{authority}` names no host"),
            "ERR_INVALID_ARG_VALUE",
        ));
    }
    Ok(Authority { host, port, tls })
}

/// The session's driver: connect, hand the connection to `h2`, and pump.
///
/// The `Connection` future and the request channel are both awaited on one
/// small runtime, because `h2` needs the connection polled for anything to
/// happen and the commands are what drive it.
fn drive_session(
    authority: Authority,
    reject_unauthorized: bool,
    mut commands: tokio::sync::mpsc::UnboundedReceiver<SessionCommand>,
    on_event: Arc<dyn Fn(H2Event) + Send + Sync>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            on_event(H2Event::Error {
                stream: 0,
                message: format!("the session runtime could not start: {error}"),
            });
            return;
        }
    };
    runtime.block_on(async move {
        let stream = match connect_stream(&authority, reject_unauthorized).await {
            Ok(stream) => stream,
            Err(error) => {
                on_event(H2Event::Error {
                    stream: 0,
                    message: error.message,
                });
                on_event(H2Event::Close);
                return;
            }
        };
        let (send_request, connection) = match h2::client::handshake(stream).await {
            Ok(pair) => pair,
            Err(error) => {
                on_event(H2Event::Error {
                    stream: 0,
                    message: format!("the HTTP/2 handshake failed: {error}"),
                });
                on_event(H2Event::Close);
                return;
            }
        };
        on_event(H2Event::Connect);

        let driver = {
            let on_event = on_event.clone();
            tokio::spawn(async move {
                if let Err(error) = connection.await {
                    if error.is_go_away() {
                        // node reports a peer GOAWAY as its own event, not
                        // an error; the reason code is the payload, and the
                        // last-stream-id h2 does not surface travels as 0 —
                        // the same default the fragment applies.
                        let reason = error.reason().unwrap_or(h2::Reason::NO_ERROR);
                        on_event(H2Event::GoAway {
                            last_stream_id: 0,
                            message: format!("the peer sent GOAWAY: {reason}"),
                        });
                    } else {
                        on_event(H2Event::Error {
                            stream: 0,
                            message: format!("the HTTP/2 connection ended: {error}"),
                        });
                    }
                }
            })
        };

        let mut send_request = send_request;
        let mut streams: HashMap<u64, h2::SendStream<bytes::Bytes>> = HashMap::new();
        while let Some(command) = commands.recv().await {
            match command {
                SessionCommand::Request {
                    stream,
                    headers,
                    end_stream,
                } => {
                    // The pseudo-headers are the request *line*, not extra
                    // headers: `http::HeaderName` refuses a leading colon
                    // (correctly — it is not a header name), so they are
                    // lifted into the method and the URI and only the rest
                    // are added as headers. That is also what the wire wants:
                    // `h2` derives `:method` / `:path` / `:scheme` /
                    // `:authority` from the request it is handed.
                    let mut method = "GET".to_string();
                    let mut path = "/".to_string();
                    let mut scheme = String::new();
                    let mut authority = String::new();
                    let mut regular: Vec<(String, String)> = Vec::new();
                    for (name, value) in &headers {
                        match name.as_str() {
                            ":method" => method = value.clone(),
                            ":path" => path = value.clone(),
                            ":scheme" => scheme = value.clone(),
                            ":authority" => authority = value.clone(),
                            _ => regular.push((name.clone(), value.clone())),
                        }
                    }
                    let mut builder = http::Request::builder().method(method.as_str());
                    if !scheme.is_empty() && !authority.is_empty() {
                        builder = builder.uri(format!("{scheme}://{authority}{path}"));
                    } else {
                        builder = builder.uri(path.as_str());
                    }
                    for (name, value) in &regular {
                        builder = builder.header(name.as_str(), value.as_str());
                    }
                    let request = match builder.body(()) {
                        Ok(request) => request,
                        Err(error) => {
                            on_event(H2Event::Error {
                                stream,
                                message: format!("the request headers are not valid: {error}"),
                            });
                            continue;
                        }
                    };
                    match send_request.send_request(request, end_stream) {
                        Ok((response, send_stream)) => {
                            streams.insert(stream, send_stream);
                            let on_event = on_event.clone();
                            tokio::spawn(async move {
                                pump_response(stream, response, on_event).await;
                            });
                        }
                        Err(error) => {
                            on_event(H2Event::Error {
                                stream,
                                message: format!("the stream could not be opened: {error}"),
                            });
                        }
                    }
                }
                SessionCommand::Write { stream, bytes } => {
                    if let Some(send_stream) = streams.get_mut(&stream) {
                        if let Err(error) = send_stream.send_data(bytes::Bytes::from(bytes), false)
                        {
                            on_event(H2Event::Error {
                                stream,
                                message: format!("the stream could not be written: {error}"),
                            });
                        }
                    }
                }
                SessionCommand::End { stream } => {
                    if let Some(mut send_stream) = streams.remove(&stream) {
                        let _ = send_stream.send_data(bytes::Bytes::new(), true);
                    }
                }
                SessionCommand::Reset { stream, code } => {
                    if let Some(mut send_stream) = streams.remove(&stream) {
                        send_stream.send_reset(h2::Reason::from(code));
                    }
                }
                SessionCommand::Close => break,
            }
        }
        driver.abort();
        on_event(H2Event::Close);
    });
}

/// Open the transport: TCP, wrapped in TLS when the scheme says so.
async fn connect_stream(
    authority: &Authority,
    reject_unauthorized: bool,
) -> Result<Transport, H2Error> {
    let socket = tokio::net::TcpStream::connect((authority.host.as_str(), authority.port))
        .await
        .map_err(|error| {
            H2Error::coded(
                format!(
                    "the connection to {}:{} failed: {error}",
                    authority.host, authority.port
                ),
                "ERR_HTTP2_SESSION_ERROR",
            )
        })?;
    if !authority.tls {
        return Ok(Transport::Plain(socket));
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("the ring provider supports the default protocol versions");
    let config = if reject_unauthorized {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        builder.with_root_certificates(roots).with_no_client_auth()
    } else {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(crate::net_tcp::AcceptAnyCertificate::new(
                provider,
            )))
            .with_no_client_auth()
    };
    // HTTP/2 over TLS requires ALPN, and a server that does not negotiate it
    // is speaking HTTP/1.1 — which is a failure here rather than a silent
    // downgrade, because the caller asked for an HTTP/2 session.
    let mut config = config;
    config.alpn_protocols = vec![b"h2".to_vec()];
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let server_name =
        rustls::pki_types::ServerName::try_from(authority.host.clone()).map_err(|_| {
            H2Error::coded(
                format!("`{}` is not a valid server name", authority.host),
                "ERR_INVALID_ARG_VALUE",
            )
        })?;
    let stream = connector
        .connect(server_name, socket)
        .await
        .map_err(|error| {
            H2Error::coded(
                format!("the TLS handshake failed: {error}"),
                "ERR_HTTP2_SESSION_ERROR",
            )
        })?;
    Ok(Transport::Tls(Box::new(stream)))
}

/// The two transports an HTTP/2 session can run over.
enum Transport {
    Plain(tokio::net::TcpStream),
    Tls(Box<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>),
}

impl tokio::io::AsyncRead for Transport {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buffer: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => std::pin::Pin::new(stream).poll_read(cx, buffer),
            Self::Tls(stream) => std::pin::Pin::new(stream).poll_read(cx, buffer),
        }
    }
}

impl tokio::io::AsyncWrite for Transport {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(stream) => std::pin::Pin::new(stream).poll_write(cx, bytes),
            Self::Tls(stream) => std::pin::Pin::new(stream).poll_write(cx, bytes),
        }
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => std::pin::Pin::new(stream).poll_flush(cx),
            Self::Tls(stream) => std::pin::Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => std::pin::Pin::new(stream).poll_shutdown(cx),
            Self::Tls(stream) => std::pin::Pin::new(stream).poll_shutdown(cx),
        }
    }
}

/// Forward one stream's response to JavaScript.
async fn pump_response(
    stream: u64,
    response: h2::client::ResponseFuture,
    on_event: Arc<dyn Fn(H2Event) + Send + Sync>,
) {
    let response = match response.await {
        Ok(response) => response,
        Err(error) => {
            on_event(H2Event::Error {
                stream,
                message: format!("the stream failed: {error}"),
            });
            return;
        }
    };
    let status = response.status().as_u16();
    let headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.to_string(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            )
        })
        .collect();
    on_event(H2Event::Response {
        stream,
        headers,
        status,
    });
    let mut body = response.into_body();
    while let Some(chunk) = body.data().await {
        match chunk {
            Ok(bytes) => on_event(H2Event::Data {
                stream,
                bytes: bytes.to_vec(),
            }),
            Err(error) => {
                on_event(H2Event::Error {
                    stream,
                    message: format!("the response body failed: {error}"),
                });
                return;
            }
        }
    }
    on_event(H2Event::End { stream });
}

/// One event as the JSON the fragment reads.
///
/// `t` names the event, the way `net_tcp::event_to_json` does — one
/// convention for both live transports rather than two.
pub(crate) fn event_to_json(event: &H2Event) -> String {
    use base64::Engine as _;
    let payload = match event {
        H2Event::Connect => serde_json::json!({ "t": "connect" }),
        H2Event::Response {
            stream,
            headers,
            status,
        } => {
            // `rawHeaders`' flat array, because HTTP/2 header names repeat
            // and an object would collapse them.
            let flat: Vec<&String> = headers.iter().flat_map(|(n, v)| [n, v]).collect();
            serde_json::json!({
                "t": "response",
                "stream": stream,
                "status": status,
                "rawHeaders": flat,
            })
        }
        H2Event::Data { stream, bytes } => serde_json::json!({
            "t": "data",
            "stream": stream,
            "base64": base64::engine::general_purpose::STANDARD.encode(bytes),
        }),
        H2Event::End { stream } => serde_json::json!({ "t": "end", "stream": stream }),
        H2Event::Error { stream, message } => serde_json::json!({
            "t": "error",
            "stream": stream,
            "message": message,
        }),
        H2Event::Close => serde_json::json!({ "t": "close" }),
        H2Event::GoAway {
            last_stream_id,
            message,
        } => serde_json::json!({
            "t": "goaway",
            "lastStreamID": last_stream_id,
            "message": message,
        }),
    };
    payload.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_authority_splits_into_host_port_and_scheme() {
        let https = parse_authority("https://example.com").expect("https");
        assert_eq!(https.host, "example.com");
        assert_eq!(https.port, 443);
        assert!(https.tls);

        let http = parse_authority("http://example.com:8080").expect("http");
        assert_eq!(http.port, 8080);
        assert!(!http.tls);

        // A trailing path is allowed and ignored, as node allows it.
        let with_path = parse_authority("https://example.com/api/v1").expect("path");
        assert_eq!(with_path.host, "example.com");
        assert_eq!(with_path.port, 443);
    }

    #[test]
    fn a_relative_authority_is_refused() {
        let error = parse_authority("example.com").expect_err("must refuse");
        assert_eq!(error.code, Some("ERR_INVALID_ARG_VALUE"));
    }
}
