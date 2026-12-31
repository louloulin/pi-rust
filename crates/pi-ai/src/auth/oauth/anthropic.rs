//! Anthropic (Claude Pro/Max) OAuth flow — port of
//! `packages/ai/src/auth/oauth/anthropic.ts`.
//!
//! Authorization-code + PKCE against `claude.ai/oauth/authorize`, token
//! exchange at `platform.claude.com/v1/oauth/token`. Two login methods:
//!
//! * **browser** — a loopback server on a kernel-chosen port receives the
//!   redirect (Anthropic accepts any loopback port); the user may instead
//!   paste the final redirect URL. The PKCE verifier doubles as `state`.
//! * **copy code** — headless: Anthropic shows `code#state` on its own page,
//!   which the user pastes back.
//!
//! `to_auth` returns the access token as the api key; the Anthropic adapter
//! recognises `sk-ant-oat…` tokens and switches to Bearer auth with the
//! Claude Code identity (see `providers::anthropic`).

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;

use super::callback::LocalCallbackServer;
use super::http;
use super::pkce::generate_pkce;
use super::util::{
    encode_query, now_ms, parse_authorization_input, wait_for_callback_or_paste, CallbackOrPaste,
};
use crate::auth::types::{
    AuthEvent, AuthInteraction, AuthPrompt, AuthPromptOption, ModelAuth, OAuthAuth, OAuthCredential,
};
use crate::auth::AuthError;
use crate::providers::registry::OAuthKindSpec;
use crate::types::AbortSignal;

/// Public client id of the Claude Code OAuth app.
const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const AUTHORIZE_URL: &str = "https://claude.ai/oauth/authorize";
const TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
const CALLBACK_PORT: u16 = 53692;
const CALLBACK_PATH: &str = "/callback";
const COPY_CODE_REDIRECT_URI: &str = "https://platform.claude.com/oauth/code/callback";
const BROWSER_LOGIN_METHOD: &str = "browser";
const COPY_CODE_LOGIN_METHOD: &str = "copy_code";
const SCOPES: &str = "org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload";
/// Refresh this long before the reported expiry.
const EXPIRY_SKEW_MS: i64 = 5 * 60 * 1000;

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
}

fn credential_from(token: TokenResponse) -> OAuthCredential {
    OAuthCredential {
        refresh: token.refresh_token,
        access: token.access_token,
        expires: now_ms() + token.expires_in * 1000 - EXPIRY_SKEW_MS,
        extra: Default::default(),
    }
}

async fn post_token(
    body: serde_json::Value,
    what: &str,
    signal: &AbortSignal,
) -> Result<OAuthCredential, AuthError> {
    let client = http::client();
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        http::post_json(&client, TOKEN_URL, body, signal),
    )
    .await
    .map_err(|_| AuthError::Store(format!("{what} timed out; url={TOKEN_URL}")))?
    .map_err(|error| {
        AuthError::Store(format!("{what} request failed; url={TOKEN_URL}; {error}"))
    })?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(AuthError::Store(format!(
            "{what} failed. status={status}; url={TOKEN_URL}; body={text}"
        )));
    }
    let token: TokenResponse = serde_json::from_str(&text).map_err(|error| {
        AuthError::Store(format!(
            "{what} returned invalid JSON. url={TOKEN_URL}; body={text}; {error}"
        ))
    })?;
    Ok(credential_from(token))
}

async fn exchange_authorization_code(
    code: &str,
    state: &str,
    verifier: &str,
    redirect_uri: &str,
    signal: &AbortSignal,
) -> Result<OAuthCredential, AuthError> {
    post_token(
        serde_json::json!({
            "grant_type": "authorization_code",
            "client_id": CLIENT_ID,
            "code": code,
            "state": state,
            "redirect_uri": redirect_uri,
            "code_verifier": verifier,
        }),
        "Token exchange",
        signal,
    )
    .await
}

fn authorize_url(redirect_uri: &str, challenge: &str, state: &str) -> String {
    let query = encode_query(&[
        ("code", "true"),
        ("client_id", CLIENT_ID),
        ("response_type", "code"),
        ("redirect_uri", redirect_uri),
        ("scope", SCOPES),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
        ("state", state),
    ]);
    format!("{AUTHORIZE_URL}?{query}")
}

fn login_signal(interaction: &dyn AuthInteraction) -> AbortSignal {
    interaction.signal().cloned().unwrap_or_default()
}

async fn login_browser(interaction: &dyn AuthInteraction) -> Result<OAuthCredential, AuthError> {
    let pkce = generate_pkce();
    let host = std::env::var("PI_OAUTH_CALLBACK_HOST")
        .ok()
        .filter(|host| !host.trim().is_empty())
        .unwrap_or_else(|| "127.0.0.1".to_string());
    // Without a callback server, login continues with the pasted redirect URL.
    let server = LocalCallbackServer::start(&host, CALLBACK_PATH, Some(&pkce.verifier))
        .await
        .ok();
    let redirect_uri = match &server {
        Some(server) => format!("http://localhost:{}{CALLBACK_PATH}", server.bound.port()),
        None => format!("http://localhost:{CALLBACK_PORT}{CALLBACK_PATH}"),
    };
    interaction.notify(AuthEvent::AuthUrl {
        url: authorize_url(&redirect_uri, &pkce.challenge, &pkce.verifier),
        instructions: Some(
            "Complete login in your browser. If the browser is on another machine, paste the final redirect URL here."
                .to_string(),
        ),
    });
    let result = wait_for_callback_or_paste(
        interaction,
        server,
        "Complete login in your browser, or paste the authorization code / redirect URL here:",
        Some(redirect_uri.clone()),
    )
    .await?;
    let (code, state) = match result {
        CallbackOrPaste::Callback(code) => (Some(code), pkce.verifier.clone()),
        CallbackOrPaste::Pasted(input) => {
            let (code, state) = parse_authorization_input(&input);
            if state.as_deref().is_some_and(|state| state != pkce.verifier) {
                return Err(AuthError::Store("OAuth state mismatch".to_string()));
            }
            (code, state.unwrap_or_else(|| pkce.verifier.clone()))
        }
    };
    let code = code.ok_or_else(|| AuthError::Store("Missing authorization code".to_string()))?;
    interaction.notify(AuthEvent::Progress {
        message: "Exchanging authorization code for tokens...".to_string(),
    });
    exchange_authorization_code(
        &code,
        &state,
        &pkce.verifier,
        &redirect_uri,
        &login_signal(interaction),
    )
    .await
}

async fn login_copy_code(interaction: &dyn AuthInteraction) -> Result<OAuthCredential, AuthError> {
    let pkce = generate_pkce();
    interaction.notify(AuthEvent::AuthUrl {
        url: authorize_url(COPY_CODE_REDIRECT_URI, &pkce.challenge, &pkce.verifier),
        instructions: Some(
            "Complete login in your browser, then copy the code Anthropic shows and paste it here."
                .to_string(),
        ),
    });
    let input = interaction
        .prompt(AuthPrompt::ManualCode {
            signal: interaction.signal().cloned(),
            message: "Paste the code Anthropic shows after you sign in:".to_string(),
            placeholder: Some("code#state".to_string()),
        })
        .await?;
    let (code, state) = parse_authorization_input(&input);
    if state.as_deref().is_some_and(|state| state != pkce.verifier) {
        return Err(AuthError::Store("OAuth state mismatch".to_string()));
    }
    let code = code.ok_or_else(|| AuthError::Store("Missing authorization code".to_string()))?;
    interaction.notify(AuthEvent::Progress {
        message: "Exchanging authorization code for tokens...".to_string(),
    });
    exchange_authorization_code(
        &code,
        state.as_deref().unwrap_or(&pkce.verifier),
        &pkce.verifier,
        COPY_CODE_REDIRECT_URI,
        &login_signal(interaction),
    )
    .await
}

struct AnthropicOAuth;

#[async_trait]
impl OAuthAuth for AnthropicOAuth {
    fn name(&self) -> &str {
        "Anthropic (Claude Pro/Max)"
    }

    fn is_subscription(&self) -> bool {
        true
    }

    async fn login(&self, interaction: &dyn AuthInteraction) -> Result<OAuthCredential, AuthError> {
        if interaction.signal().is_some_and(AbortSignal::is_cancelled) {
            return Err(AuthError::Aborted);
        }
        let method = interaction
            .prompt(AuthPrompt::Select {
                signal: interaction.signal().cloned(),
                message: "Select Anthropic login method:".to_string(),
                options: vec![
                    AuthPromptOption {
                        id: BROWSER_LOGIN_METHOD.to_string(),
                        label: "Browser login (default)".to_string(),
                        description: None,
                    },
                    AuthPromptOption {
                        id: COPY_CODE_LOGIN_METHOD.to_string(),
                        label: "Copy code login (headless)".to_string(),
                        description: None,
                    },
                ],
            })
            .await?;
        match method.as_str() {
            COPY_CODE_LOGIN_METHOD => login_copy_code(interaction).await,
            BROWSER_LOGIN_METHOD => login_browser(interaction).await,
            other => Err(AuthError::Store(format!(
                "Unknown Anthropic login method: {other}"
            ))),
        }
    }

    async fn refresh(
        &self,
        credential: &OAuthCredential,
        signal: &AbortSignal,
    ) -> Result<OAuthCredential, AuthError> {
        post_token(
            serde_json::json!({
                "grant_type": "refresh_token",
                "client_id": CLIENT_ID,
                "refresh_token": credential.refresh,
            }),
            "Anthropic token refresh",
            signal,
        )
        .await
    }

    async fn to_auth(&self, credential: &OAuthCredential) -> Result<ModelAuth, AuthError> {
        Ok(ModelAuth {
            api_key: Some(credential.access.clone()),
            ..ModelAuth::default()
        })
    }
}

/// Build the OAuth implementation for `anthropic`. The kind is
/// informational: the flow binds its own loopback port.
pub fn anthropic_oauth(spec: OAuthKindSpec) -> Arc<dyn OAuthAuth> {
    let _ = spec;
    Arc::new(AnthropicOAuth)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorize_url_carries_pkce_and_scopes() {
        let url = authorize_url("http://localhost:1/callback", "chal", "st");
        assert!(url.starts_with("https://claude.ai/oauth/authorize?code=true&client_id="));
        assert!(url.contains("code_challenge=chal&code_challenge_method=S256&state=st"));
        assert!(url.contains("redirect_uri=http%3A%2F%2Flocalhost%3A1%2Fcallback"));
        assert!(url.contains("scope=org%3Acreate_api_key%20user%3Aprofile"));
    }

    #[test]
    fn credential_expiry_includes_the_refresh_skew() {
        let before = now_ms();
        let credential = credential_from(TokenResponse {
            access_token: "a".into(),
            refresh_token: "r".into(),
            expires_in: 3600,
        });
        assert!(credential.expires >= before + 3_600_000 - EXPIRY_SKEW_MS);
    }
}
