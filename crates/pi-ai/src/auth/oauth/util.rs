//! Helpers shared by the callback-style OAuth flows (Anthropic, Radius).
//!
//! The Codex and OpenRouter modules predate this file and carry private
//! copies of the URL helpers; new flows use these.

use super::callback::{CallbackOutcome, LocalCallbackServer};
use crate::auth::types::{AuthInteraction, AuthPrompt};
use crate::auth::AuthError;

/// Milliseconds since the Unix epoch.
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

/// RFC 3986 percent-encoding of a query component.
pub(crate) fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decode `%XX` escapes and `+` in a query component.
pub(crate) fn percent_decode(input: &str) -> String {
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
                match (hex_digit(bytes[i + 1]), hex_digit(bytes[i + 2])) {
                    (Some(hi), Some(lo)) => {
                        out.push((hi << 4) | lo);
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

/// Build `a=1&b=2` from raw pairs, percent-encoding both sides.
pub(crate) fn encode_query(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(name, value)| format!("{}={}", percent_encode(name), percent_encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn parse_query(query: &str) -> (Option<String>, Option<String>) {
    let mut code = None;
    let mut state = None;
    for pair in query.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        match name {
            "code" => code = Some(percent_decode(value)),
            "state" => state = Some(percent_decode(value)),
            _ => {}
        }
    }
    (code, state)
}

/// Pull `(code, state)` out of what a user pastes: a redirect URL,
/// `code#state`, `code=..&state=..`, or a bare code
/// (upstream `parseAuthorizationInput`).
pub(crate) fn parse_authorization_input(input: &str) -> (Option<String>, Option<String>) {
    let value = input.trim();
    if value.is_empty() {
        return (None, None);
    }
    if value.starts_with("http://") || value.starts_with("https://") {
        let query = value
            .split_once('?')
            .map(|(_, query)| query.split('#').next().unwrap_or_default());
        return query.map_or((None, None), parse_query);
    }
    if let Some((code, state)) = value.split_once('#') {
        return (Some(code.to_string()), Some(state.to_string()));
    }
    if value.contains("code=") {
        return parse_query(value);
    }
    (Some(value.to_string()), None)
}

/// What won the race in [`wait_for_callback_or_paste`].
pub(crate) enum CallbackOrPaste {
    /// The loopback server received the redirect; the code is verified.
    Callback(String),
    /// The user pasted this text.
    Pasted(String),
}

/// Wait for the loopback callback, or for the user to paste the redirect.
///
/// An empty paste is ignored while a callback server is listening: the
/// non-interactive `AuthInteraction` answers prompts with `""`, and that must
/// not cancel a login that the browser is about to complete.
pub(crate) async fn wait_for_callback_or_paste(
    interaction: &dyn AuthInteraction,
    server: Option<LocalCallbackServer>,
    message: &str,
    placeholder: Option<String>,
) -> Result<CallbackOrPaste, AuthError> {
    let has_server = server.is_some();
    let callback = async {
        match server {
            Some(server) => match server.wait_for_code().await {
                CallbackOutcome::Code(code) => Ok(code),
                CallbackOutcome::Denied(description) => Err(AuthError::Store(format!(
                    "Authorization failed: {description}"
                ))),
                CallbackOutcome::Cancelled => std::future::pending().await,
            },
            None => std::future::pending().await,
        }
    };
    let paste = async {
        let input = interaction
            .prompt(AuthPrompt::ManualCode {
                signal: interaction.signal().cloned(),
                message: message.to_string(),
                placeholder,
            })
            .await?;
        if input.trim().is_empty() {
            if has_server {
                return std::future::pending().await;
            }
            return Err(AuthError::Store("Missing authorization code".to_string()));
        }
        Ok(input)
    };
    let cancelled = async {
        match interaction.signal() {
            Some(signal) => signal.cancelled().await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        code = callback => code.map(CallbackOrPaste::Callback),
        input = paste => input.map(CallbackOrPaste::Pasted),
        _ = cancelled => Err(AuthError::Aborted),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorization_input_forms() {
        assert_eq!(
            parse_authorization_input("http://localhost:1/cb?code=a%20b&state=s#frag"),
            (Some("a b".into()), Some("s".into()))
        );
        assert_eq!(
            parse_authorization_input("c#s"),
            (Some("c".into()), Some("s".into()))
        );
        assert_eq!(
            parse_authorization_input("code=c&state=s"),
            (Some("c".into()), Some("s".into()))
        );
        assert_eq!(
            parse_authorization_input("bare"),
            (Some("bare".into()), None)
        );
        assert_eq!(parse_authorization_input("  "), (None, None));
    }

    #[test]
    fn percent_round_trip() {
        let raw = "a b/c?d=e&f";
        assert_eq!(percent_decode(&percent_encode(raw)), raw);
        assert_eq!(encode_query(&[("k", "a b")]), "k=a%20b");
    }
}
