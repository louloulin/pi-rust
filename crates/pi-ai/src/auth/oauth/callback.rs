//! Loopback HTTP server used by OAuth callback flows (OpenAI Codex,
//! OpenRouter).
//!
//! Port of the `startLocalOAuthServer` helper in
//! `packages/ai/src/auth/oauth/openai-codex.ts` and the one-shot server in
//! `packages/ai/src/auth/oauth/openrouter.ts`. The server listens on
//! a loopback port and waits for a single request to a well-known
//! path (`/auth/callback` by default), validates the `state`
//! parameter against the caller-supplied CSRF token when the provider's
//! authorize URL sends one, then settles a one-shot promise with the
//! authorization code.
//!
//! Cancellation is exposed via [`LocalCallbackServer::cancel_wait`] so
//! a flow can race the browser callback against a `manual_code`
//! prompt — whichever resolves first wins.
//!
//! OpenRouter differs from Codex in two ways the API absorbs: its callback
//! path is minted per login (hence the owned [`String`](LocalCallbackServer::path))
//! and it sends no `state` (hence the `Option`).

use std::net::SocketAddr;
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::{oneshot, Mutex as AsyncMutex};

use super::oauth_page::{oauth_error_html, oauth_success_html};

/// Outcome of the callback wait.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallbackOutcome {
    /// Authorization code captured from the callback query.
    Code(String),
    /// The user (or the authorization server) reported a failure in the
    /// redirect's `error` / `error_description` parameters.
    Denied(String),
    /// Wait was cancelled before the callback arrived.
    Cancelled,
}

/// Handle to the loopback server returned by
/// [`LocalCallbackServer::start`].
pub struct LocalCallbackServer {
    /// Bound socket address — used to compose the `redirect_uri`.
    pub bound: SocketAddr,
    /// Path the callback is served under.
    pub path: String,
    cancel_signal: Arc<std::sync::atomic::AtomicBool>,
    server_task: Option<tokio::task::JoinHandle<()>>,
    rx: Option<oneshot::Receiver<Result<String, String>>>,
}

impl Drop for LocalCallbackServer {
    fn drop(&mut self) {
        if let Some(handle) = self.server_task.take() {
            handle.abort();
        }
        // Wake the server task's cancel arm so it doesn't block
        // forever on the listener after `.abort()`.
        self.cancel_signal
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl LocalCallbackServer {
    /// Start the server on `host:0` (kernel-chosen port) listening
    /// for a single callback at `path`.
    ///
    /// `expected_state` is the CSRF token to require in the redirect's
    /// `state` parameter; `None` means the provider's authorize URL sends
    /// no state, so there is nothing to check.
    pub async fn start(
        host: &str,
        path: impl Into<String>,
        expected_state: Option<&str>,
    ) -> Result<Self, String> {
        Self::start_on_port(host, 0, path, expected_state).await
    }

    /// [`start`](Self::start) on a specific `port` (`0` = kernel-chosen), for
    /// providers that register one fixed redirect URI.
    pub async fn start_on_port(
        host: &str,
        port: u16,
        path: impl Into<String>,
        expected_state: Option<&str>,
    ) -> Result<Self, String> {
        let path = path.into();
        let listener = TcpListener::bind((host, port)).await.map_err(|err| {
            format!("failed to bind loopback OAuth server on {host}:{port}: {err}")
        })?;
        let bound = listener
            .local_addr()
            .map_err(|err| format!("could not read loopback OAuth server bound address: {err}"))?;

        let (tx, rx) = oneshot::channel::<Result<String, String>>();
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel_for_task = cancel.clone();
        let expected_state = expected_state.map(str::to_string);
        let path_for_task = path.clone();

        // Server task: accept until either we settle the channel
        // (success) or the cancel flag flips (cancellation).
        let server_task = tokio::spawn(async move {
            let tx = Arc::new(AsyncMutex::new(Some(tx)));
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let Ok((mut stream, _peer)) = accepted else {
                            return;
                        };
                        let outcome = handle_request(
                            &mut stream,
                            &path_for_task,
                            expected_state.as_deref(),
                        ).await;
                        match outcome {
                            HandleOutcome::Settled(result) => {
                                let mut guard = tx.lock().await;
                                let tx = guard.take();
                                drop(guard);
                                if let Some(tx) = tx {
                                    let _ = tx.send(result);
                                }
                                // The success response was already
                                // written by `handle_request` so the
                                // client can close its socket cleanly.
                                return;
                            }
                            HandleOutcome::Response(status, body) => {
                                let _ = tokio::time::timeout(
                                    std::time::Duration::from_secs(2),
                                    write_response(&mut stream, status, &body)
                                ).await;
                            }
                            HandleOutcome::Cancelled => {
                                // Connection died before we could read.
                            }
                        }
                    }
                    _ = wait_for_cancel(&cancel_for_task) => {
                        // Drop the sender so the receiver wakes with a
                        // closed-channel error — the OpenAI Codex flow
                        // translates that into `CallbackOutcome::Cancelled`.
                        let mut guard = tx.lock().await;
                        guard.take();
                        return;
                    }
                }
            }
        });

        Ok(Self {
            bound,
            path,
            cancel_signal: cancel,
            server_task: Some(server_task),
            rx: Some(rx),
        })
    }

    /// Cancel the wait without dropping the callback handle.
    pub fn cancel_wait(&self) {
        self.cancel_signal
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Wait for the callback to fire. Returns `Cancelled` if the wait
    /// was cancelled before the callback arrived.
    pub async fn wait_for_code(mut self) -> CallbackOutcome {
        let mut rx = self.rx.take().expect("rx taken exactly once");
        // Poll the channel alongside the cancel flag. The server task
        // settles `tx` on success or drops it on cancellation; awaiting
        // `rx` directly resolves with either the code or a recv error
        // that we map to `Cancelled`.
        tokio::select! {
            biased;
            _ = wait_for_cancel(&self.cancel_signal) => CallbackOutcome::Cancelled,
            received = &mut rx => match received {
                Ok(Ok(code)) => CallbackOutcome::Code(code),
                Ok(Err(description)) => CallbackOutcome::Denied(description),
                Err(_) => CallbackOutcome::Cancelled,
            },
        }
    }
}

async fn wait_for_cancel(flag: &Arc<std::sync::atomic::AtomicBool>) {
    while !flag.load(std::sync::atomic::Ordering::SeqCst) {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

enum HandleOutcome {
    /// Authorization code captured (or an authorization error reported) —
    /// settle the callback channel.
    Settled(Result<String, String>),
    /// Write an HTTP response and keep accepting.
    Response(u16, String),
    /// Connection died before we could read.
    Cancelled,
}

async fn handle_request(
    stream: &mut tokio::net::TcpStream,
    expected_path: &str,
    expected_state: Option<&str>,
) -> HandleOutcome {
    use tokio::io::AsyncReadExt;

    let mut buf = [0u8; 4096];
    let mut total = Vec::new();
    let mut header_end = None;
    let read_result = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            match stream.read(&mut buf).await {
                Ok(0) => return Err(()),
                Ok(n) => {
                    total.extend_from_slice(&buf[..n]);
                    if let Some(idx) = total.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(idx + 4);
                        return Ok(());
                    }
                    if total.len() > 16 * 1024 {
                        return Err(());
                    }
                }
                Err(_) => return Err(()),
            }
        }
    })
    .await;
    if read_result.is_err() {
        return HandleOutcome::Cancelled;
    }
    let header_end = match header_end {
        Some(end) => end,
        None => return HandleOutcome::Cancelled,
    };
    let _body_after_headers = &total[header_end..];

    let request_line = total
        .split(|b| *b == b'\n')
        .next()
        .and_then(|line| std::str::from_utf8(line).ok())
        .unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");

    if method != "GET" && method != "POST" {
        return HandleOutcome::Response(405, oauth_error_html("Method not allowed", None));
    }
    let (path, query) = match target.find('?') {
        Some(idx) => (&target[..idx], &target[idx + 1..]),
        None => (target, ""),
    };
    if path != expected_path {
        return HandleOutcome::Response(404, oauth_error_html("Callback route not found", None));
    }
    let params = parse_form_urlencoded(query);
    // An authorization server reports a refusal in the redirect itself.
    // Failing loudly beats waiting out the login timeout on a page the
    // user already closed.
    if let Some(error) = params.get("error") {
        let description = params
            .get("error_description")
            .cloned()
            .unwrap_or_else(|| error.clone());
        let _ = write_response(
            stream,
            400,
            &oauth_error_html("Authorization was denied.", Some(&description)),
        )
        .await;
        return HandleOutcome::Settled(Err(description));
    }
    if let Some(expected_state) = expected_state {
        let state = params.get("state").cloned().unwrap_or_default();
        if state != expected_state {
            return HandleOutcome::Response(400, oauth_error_html("State mismatch", None));
        }
    }
    let Some(code) = params.get("code").cloned() else {
        return HandleOutcome::Response(400, oauth_error_html("Missing authorization code", None));
    };
    // The success response carries the page the browser shows after
    // sign-in. Write it through `write_response` so the headers are
    // well-formed (HTTP/1.1 + Content-Length + Connection: close) and
    // reqwest on the client side can parse them.
    let _ = write_response(
        stream,
        200,
        &oauth_success_html("Sign-in complete. You can close this window."),
    )
    .await;
    HandleOutcome::Settled(Ok(code))
}

async fn write_response(
    stream: &mut tokio::net::TcpStream,
    status: u16,
    body: &str,
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let status_text = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        _ => "Internal Server Error",
    };
    let body = body.as_bytes();
    let response = format!(
        "HTTP/1.1 {status} {status_text}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}

/// Parse `application/x-www-form-urlencoded` query strings into a
/// simple map. We avoid the `url` crate because the only thing we
/// parse is a `key=value&key=value` block, not a full URL.
fn parse_form_urlencoded(input: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    for pair in input.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.find('=') {
            Some(idx) => (&pair[..idx], &pair[idx + 1..]),
            None => (pair, ""),
        };
        let key = percent_decode(k);
        let value = percent_decode(v);
        out.insert(key, value);
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = hex_digit(bytes[i + 1]);
                let lo = hex_digit(bytes[i + 2]);
                match (hi, lo) {
                    (Some(h), Some(l)) => {
                        out.push((h << 4) | l);
                        i += 3;
                    }
                    _ => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::oauth::http::client;

    #[test]
    fn parse_form_urlencoded_round_trips_simple_pairs() {
        let parsed = parse_form_urlencoded("code=abc&state=xyz");
        assert_eq!(parsed.get("code").map(String::as_str), Some("abc"));
        assert_eq!(parsed.get("state").map(String::as_str), Some("xyz"));
    }

    #[test]
    fn parse_form_urlencoded_decodes_percent_encoded_values() {
        let parsed = parse_form_urlencoded("redirect=http%3A%2F%2Flocalhost");
        assert_eq!(
            parsed.get("redirect").map(String::as_str),
            Some("http://localhost")
        );
    }

    #[test]
    fn parse_form_urlencoded_handles_plus_as_space() {
        let parsed = parse_form_urlencoded("msg=hello+world");
        assert_eq!(parsed.get("msg").map(String::as_str), Some("hello world"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn server_receives_a_callback() {
        let server = LocalCallbackServer::start("127.0.0.1", "/auth/callback", Some("expected"))
            .await
            .unwrap();
        let port = server.bound.port();
        let client = client();
        let url = format!("http://127.0.0.1:{port}/auth/callback?code=abc&state=expected");
        let response = client.get(&url).send().await.unwrap();
        assert!(response.status().is_success());
        let outcome = server.wait_for_code().await;
        assert_eq!(outcome, CallbackOutcome::Code("abc".into()));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_provider_that_sends_no_state_is_not_state_checked() {
        // OpenRouter's authorize URL carries only callback_url /
        // code_challenge / code_challenge_method, so there is no state to
        // verify — demanding one would reject every real callback.
        let server = LocalCallbackServer::start("127.0.0.1", "/oauth/callback/abc-123", None)
            .await
            .unwrap();
        let port = server.bound.port();
        let client = client();
        let url = format!("http://127.0.0.1:{port}/oauth/callback/abc-123?code=xyz");
        let response = client.get(&url).send().await.unwrap();
        assert!(response.status().is_success());
        let outcome = server.wait_for_code().await;
        assert_eq!(outcome, CallbackOutcome::Code("xyz".into()));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_denied_authorization_settles_with_the_description() {
        // The user closed the consent dialog or the provider refused. The
        // login must end now rather than sitting out the timeout on a page
        // the user has already left.
        let server = LocalCallbackServer::start("127.0.0.1", "/auth/callback", None)
            .await
            .unwrap();
        let port = server.bound.port();
        let client = client();
        let url = format!(
            "http://127.0.0.1:{port}/auth/callback?error=access_denied\
             &error_description=User+said+no"
        );
        let response = client.get(&url).send().await.unwrap();
        assert_eq!(response.status().as_u16(), 400);
        let outcome = server.wait_for_code().await;
        assert_eq!(outcome, CallbackOutcome::Denied("User said no".into()));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn server_rejects_state_mismatch() {
        let server = LocalCallbackServer::start("127.0.0.1", "/auth/callback", Some("expected"))
            .await
            .unwrap();
        let port = server.bound.port();
        let client = client();
        let url = format!("http://127.0.0.1:{port}/auth/callback?code=abc&state=other");
        let _ = client.get(&url).send().await.unwrap();
        // The server rejected the request without settling the channel,
        // so cancel the wait to avoid blocking on a callback that will
        // never arrive.
        server.cancel_wait();
        let outcome = server.wait_for_code().await;
        assert_eq!(outcome, CallbackOutcome::Cancelled);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cancel_returns_cancelled_outcome() {
        let server = LocalCallbackServer::start("127.0.0.1", "/auth/callback", Some("expected"))
            .await
            .unwrap();
        server.cancel_wait();
        let outcome = server.wait_for_code().await;
        assert_eq!(outcome, CallbackOutcome::Cancelled);
    }
}
