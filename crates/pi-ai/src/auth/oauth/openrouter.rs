//! OpenRouter OAuth PKCE flow — port of
//! `packages/ai/src/auth/oauth/openrouter.ts`.
//!
//! The shape is PKCE with two differences from the OpenAI Codex flow:
//!
//! * **The result is a key, not a token pair.** OpenRouter exchanges the
//!   authorization code for a permanent, user-controlled API key, so there
//!   is nothing to refresh — `refresh` is the identity, and the credential
//!   is stored with an `expires` far in the future.
//! * **There is no `state`.** The authorize URL carries only
//!   `callback_url` / `code_challenge` / `code_challenge_method`, so there
//!   is no CSRF token to verify.
//!
//! The callback path is minted per login on an ephemeral port, and the
//! browser callback is raced against a `manual_code` prompt so a remote or
//! headless session can paste the redirect URL when the browser cannot
//! reach `127.0.0.1`.

use std::sync::Arc;

use async_trait::async_trait;

use super::callback::{CallbackOutcome, LocalCallbackServer};
use super::http;
use super::pkce::generate_pkce;
use crate::auth::types::{
    AuthEvent, AuthInteraction, AuthPrompt, ModelAuth, OAuthAuth, OAuthCredential,
};
use crate::auth::AuthError;
use crate::providers::registry::OAuthKindSpec;
use crate::types::AbortSignal;

const AUTHORIZE_URL: &str = "https://openrouter.ai/auth";
const TOKEN_URL: &str = "https://openrouter.ai/api/v1/auth/keys";
const LOGIN_TIMEOUT_SECONDS: u64 = 5 * 60;

/// Loopback host the callback server binds, overridable for setups where
/// `127.0.0.1` is not reachable from the browser (`getCallbackHost`
/// upstream).
fn callback_host() -> String {
    std::env::var("PI_OAUTH_CALLBACK_HOST")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

/// A fresh, unguessable path segment for the callback route.
///
/// Upstream uses `crypto.randomUUID()`; the shape is irrelevant here
/// because the path is only ever compared against itself, and `uuid` is
/// not in this crate's dependency set.
fn random_path_segment() -> String {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).expect("OS RNG must be available on every supported target");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn build_authorize_url(callback_url: &str, challenge: &str) -> String {
    let mut url = String::from(AUTHORIZE_URL);
    url.push_str("?callback_url=");
    url.push_str(&percent_encode(callback_url));
    url.push_str("&code_challenge=");
    url.push_str(challenge);
    url.push_str("&code_challenge_method=S256");
    url
}

/// Pull the authorization code out of whatever the user pasted.
///
/// Upstream accepts a full redirect URL, a bare query string, or the code
/// on its own — a remote browser can only give the first form, and a
/// terminal can only give the second.
fn parse_authorization_input(input: &str) -> Option<String> {
    let value = input.trim();
    if value.is_empty() {
        return None;
    }
    if let Some(idx) = value.find('?') {
        if let Some(code) = query_param(&value[idx + 1..], "code") {
            return Some(code);
        }
    }
    if value.contains("code=") {
        return query_param(value, "code");
    }
    Some(value.to_string())
}

/// One `key=value` out of a query string, percent-decoded.
fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        if key == name {
            Some(percent_decode(value))
        } else {
            None
        }
    })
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
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push(((h << 4) | l) as u8);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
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

/// The provider's explanation of a failed exchange.
///
/// `error_description` first, then `message`, then a flat `error` string,
/// then `error.message` — the shapes OpenRouter and its proxies use.
fn error_detail(body: &serde_json::Value) -> Option<String> {
    for name in ["error_description", "message", "error"] {
        if let Some(value) = body.get(name).and_then(serde_json::Value::as_str) {
            return Some(value.to_string());
        }
    }
    body.get("error")
        .and_then(|error| error.get("message"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

async fn exchange_authorization_code(
    code: &str,
    verifier: &str,
    signal: &AbortSignal,
) -> Result<OAuthCredential, AuthError> {
    let client = http::client();
    let response = http::post_json(
        &client,
        TOKEN_URL,
        serde_json::json!({
            "code": code,
            "code_verifier": verifier,
            "code_challenge_method": "S256",
        }),
        signal,
    )
    .await
    .map_err(|err| AuthError::Store(format!("OpenRouter OAuth key exchange failed: {err}")))?;

    let status = response.status();
    let body: serde_json::Value = response
        .json()
        .await
        .map_err(|err| AuthError::Store(format!("invalid OpenRouter OAuth response: {err}")))?;

    if !status.is_success() {
        let detail = error_detail(&body);
        return Err(AuthError::Store(match detail {
            Some(detail) => {
                format!("OpenRouter OAuth key exchange failed (HTTP {status}): {detail}")
            }
            None => format!("OpenRouter OAuth key exchange failed (HTTP {status})"),
        }));
    }

    let key = body
        .get("key")
        .and_then(serde_json::Value::as_str)
        .filter(|key| !key.is_empty())
        .ok_or_else(|| {
            AuthError::Store("OpenRouter OAuth response carries no \"key\"".to_string())
        })?;

    Ok(OAuthCredential {
        access: key.to_string(),
        // The key does not expire, so there is nothing to refresh and the
        // stored credential is valid indefinitely.
        refresh: String::new(),
        expires: i64::MAX,
        extra: Default::default(),
    })
}

async fn login(interaction: &dyn AuthInteraction) -> Result<OAuthCredential, AuthError> {
    let pkce = generate_pkce();
    let host = callback_host();
    let path = format!("/oauth/callback/{}", random_path_segment());

    // No `state`: OpenRouter's authorize URL does not send one.
    let server = LocalCallbackServer::start(&host, path.clone(), None)
        .await
        .map_err(AuthError::Store)?;
    let callback_url = format!("http://{host}:{}{path}", server.bound.port());

    interaction.notify(AuthEvent::AuthUrl {
        url: build_authorize_url(&callback_url, &pkce.challenge),
        instructions: Some(
            "Complete sign-in in your browser. If the browser is on another machine, \
             paste the final redirect URL here."
                .to_string(),
        ),
    });

    let manual_signal = AbortSignal::native(tokio_util::sync::CancellationToken::new());
    let manual_prompt = AuthPrompt::ManualCode {
        signal: Some(manual_signal.clone()),
        message:
            "Complete sign-in in your browser, or paste the authorization code / redirect URL here:"
                .to_string(),
        placeholder: Some(callback_url.clone()),
    };

    let server_task = tokio::spawn(async move {
        tokio::time::timeout(
            std::time::Duration::from_secs(LOGIN_TIMEOUT_SECONDS),
            server.wait_for_code(),
        )
        .await
    });

    // Race the browser callback against the paste prompt: whichever the
    // user completes first is the answer, and the other is abandoned.
    let code = tokio::select! {
        outcome = server_task => match outcome {
            Ok(Ok(CallbackOutcome::Code(code))) => Some(code),
            Ok(Ok(CallbackOutcome::Denied(description))) => {
                return Err(AuthError::Store(format!(
                    "OpenRouter authorization failed: {description}"
                )));
            }
            // A no-op submit of the manual prompt is the default answer the
            // driver gives when it has no dialog to show, and it must not
            // be mistaken for a real code.
            Ok(Ok(CallbackOutcome::Cancelled)) => None,
            Err(_) => None,
            Ok(Err(_)) => {
                return Err(AuthError::Store("OpenRouter OAuth login timed out".to_string()));
            }
        },
        pasted = interaction.prompt(manual_prompt) => match pasted {
            Ok(input) => parse_authorization_input(&input),
            Err(err) => return Err(err),
        },
    };
    // Dismiss the prompt that lost the race, so a dialog-based driver does
    // not leave it on screen after the login has already settled.
    manual_signal.cancel();

    let code = code
        .filter(|code| !code.is_empty())
        .ok_or_else(|| AuthError::Store("Missing authorization code".to_string()))?;
    let signal = interaction
        .signal()
        .cloned()
        .unwrap_or_else(AbortSignal::new);
    exchange_authorization_code(&code, &pkce.verifier, &signal).await
}

struct OpenRouterOAuth;

#[async_trait]
impl OAuthAuth for OpenRouterOAuth {
    fn name(&self) -> &'static str {
        "OpenRouter OAuth"
    }

    fn login_label(&self) -> Option<&'static str> {
        Some("Sign in with OpenRouter")
    }

    async fn login(&self, interaction: &dyn AuthInteraction) -> Result<OAuthCredential, AuthError> {
        if let Some(signal) = interaction.signal() {
            if signal.is_cancelled() {
                return Err(AuthError::Aborted);
            }
        }
        login(interaction).await
    }

    async fn refresh(
        &self,
        credential: &OAuthCredential,
        _signal: &AbortSignal,
    ) -> Result<OAuthCredential, AuthError> {
        // The exchanged credential is a permanent key, not an expiring
        // access token: there is nothing to refresh.
        Ok(credential.clone())
    }

    async fn to_auth(&self, credential: &OAuthCredential) -> Result<ModelAuth, AuthError> {
        Ok(ModelAuth {
            api_key: Some(credential.access.clone()),
            ..ModelAuth::default()
        })
    }
}

/// Build the OAuth implementation for `openrouter`.
pub fn openrouter_oauth(spec: OAuthKindSpec) -> Arc<dyn OAuthAuth> {
    // The flow drives its own loopback server on a kernel-chosen port, so
    // the spec's port range is informational — the same arrangement the
    // OpenAI Codex flow uses.
    let _ = spec;
    Arc::new(OpenRouterOAuth)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_redirect_url_yields_the_code() {
        assert_eq!(
            parse_authorization_input("http://127.0.0.1:5321/oauth/callback/abc?code=xyz789"),
            Some("xyz789".to_string())
        );
    }

    #[test]
    fn a_bare_query_string_yields_the_code() {
        assert_eq!(
            parse_authorization_input("?code=xyz789&state=ignored"),
            Some("xyz789".to_string())
        );
        assert_eq!(
            parse_authorization_input("code=xyz789"),
            Some("xyz789".to_string())
        );
    }

    #[test]
    fn a_bare_code_is_taken_as_is() {
        assert_eq!(
            parse_authorization_input("  xyz789  "),
            Some("xyz789".to_string())
        );
    }

    #[test]
    fn an_empty_paste_is_no_code() {
        // The driver answers an empty manual prompt by default, and that
        // default must not be exchanged as if the user had typed a code.
        assert_eq!(parse_authorization_input(""), None);
        assert_eq!(parse_authorization_input("   "), None);
    }

    #[test]
    fn a_percent_encoded_code_is_decoded() {
        assert_eq!(
            parse_authorization_input("http://h/cb?code=a%2Bb%2Fc%3D"),
            Some("a+b/c=".to_string())
        );
    }

    #[test]
    fn error_detail_reads_each_shape_the_api_returns() {
        assert_eq!(
            error_detail(&serde_json::json!({ "error_description": "bad code" })),
            Some("bad code".to_string())
        );
        assert_eq!(
            error_detail(&serde_json::json!({ "message": "nope" })),
            Some("nope".to_string())
        );
        assert_eq!(
            error_detail(&serde_json::json!({ "error": "flat" })),
            Some("flat".to_string())
        );
        assert_eq!(
            error_detail(&serde_json::json!({ "error": { "message": "nested" } })),
            Some("nested".to_string())
        );
        assert_eq!(error_detail(&serde_json::json!({})), None);
    }

    #[test]
    fn the_authorize_url_carries_the_callback_and_the_challenge() {
        let url = build_authorize_url("http://127.0.0.1:5321/oauth/callback/abc", "chal");
        assert!(url.starts_with("https://openrouter.ai/auth?"));
        // The callback URL's own `:` and `/` must be encoded or the
        // provider reads a truncated value.
        assert!(url.contains("callback_url=http%3A%2F%2F127.0.0.1%3A5321%2Foauth%2Fcallback%2Fabc"));
        assert!(url.contains("&code_challenge=chal"));
        assert!(url.ends_with("&code_challenge_method=S256"));
    }

    #[test]
    fn each_callback_path_segment_is_unique() {
        assert_ne!(random_path_segment(), random_path_segment());
        assert_eq!(random_path_segment().len(), 32);
    }

    #[tokio::test]
    async fn the_stored_credential_is_the_key_itself() {
        let auth = openrouter_oauth(OAuthKindSpec::Callback { port_range: (0, 0) });
        let credential = OAuthCredential {
            access: "sk-or-v1-abc".to_string(),
            refresh: String::new(),
            expires: i64::MAX,
            extra: Default::default(),
        };
        // Nothing to refresh: a key that does not expire must survive the
        // resolver's refresh step unchanged.
        let refreshed = auth
            .refresh(&credential, &AbortSignal::new())
            .await
            .unwrap();
        assert_eq!(refreshed, credential);
        let model_auth = auth.to_auth(&credential).await.unwrap();
        assert_eq!(model_auth.api_key.as_deref(), Some("sk-or-v1-abc"));
        assert_eq!(auth.login_label(), Some("Sign in with OpenRouter"));
    }
}
