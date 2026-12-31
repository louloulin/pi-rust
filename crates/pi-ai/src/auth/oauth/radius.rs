//! Radius gateway OAuth flow — port of `packages/ai/src/auth/oauth/radius.ts`.
//!
//! Radius is a pi-messages gateway; its OAuth endpoints live on the gateway
//! itself (`/v1/oauth`, `/v1/oauth/token`, `/v1/oauth/device`) and only the
//! interactive authorization endpoint is discovered. Two login methods:
//!
//! * **browser** — PKCE authorization code; the redirect goes to the fixed
//!   loopback URI `http://127.0.0.1:1456/oauth/callback` that the gateway's
//!   OAuth client (`pi-gateway`) has registered.
//! * **device code** — RFC 8628 for signing in from another device.
//!
//! The access token is the provider's api key (`to_auth`). Radius's dynamic
//! per-account model catalog (`GET /v1/config`) is not fetched; the shipped
//! baseline catalog is used.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use super::callback::{CallbackOutcome, LocalCallbackServer};
use super::device_code::{poll_device_code, PollOptions, PollStatus};
use super::http;
use super::pkce::generate_pkce;
use super::util::{encode_query, now_ms};
use crate::auth::types::{
    AuthEvent, AuthInteraction, AuthPrompt, AuthPromptOption, ModelAuth, OAuthAuth, OAuthCredential,
};
use crate::auth::AuthError;
use crate::providers::registry::OAuthKindSpec;
use crate::types::AbortSignal;

/// Default gateway origin (`DEFAULT_RADIUS_GATEWAY`).
pub const DEFAULT_GATEWAY: &str = "https://radius.pi.dev";

const CALLBACK_HOST: &str = "127.0.0.1";
const CALLBACK_PORT: u16 = 1456;
const CALLBACK_PATH: &str = "/oauth/callback";
const TOKEN_EXPIRY_SKEW_MS: i64 = 60_000;
const LOGIN_METHOD_BROWSER: &str = "browser";
const LOGIN_METHOD_DEVICE_CODE: &str = "device-code";
const OAUTH_CLIENT_ID: &str = "pi-gateway";
const OAUTH_SCOPE: &str = "gateway offline_access";
const DEVICE_CODE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// A token-endpoint failure with its OAuth `error` code, so the device poll
/// can tell `authorization_pending` from a real failure.
struct OAuthResponseError {
    oauth_error: Option<String>,
    message: String,
}

enum TokenError {
    OAuth(OAuthResponseError),
    Other(AuthError),
}

impl From<AuthError> for TokenError {
    fn from(error: AuthError) -> Self {
        TokenError::Other(error)
    }
}

impl TokenError {
    fn into_auth_error(self) -> AuthError {
        match self {
            TokenError::OAuth(error) => AuthError::Store(error.message),
            TokenError::Other(error) => error,
        }
    }
}

/// Normalize a gateway to an origin without a trailing slash
/// (`normalizeRadiusGatewayUrl`).
pub fn normalize_gateway_url(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    let with_scheme = if lower.starts_with("http://") || lower.starts_with("https://") {
        value.to_string()
    } else {
        format!("https://{value}")
    };
    with_scheme.trim_end_matches('/').to_string()
}

fn gateway_url(gateway: &str, path: &str) -> String {
    format!("{gateway}{path}")
}

fn read_error(status: u16, body: &str, message: &str) -> OAuthResponseError {
    let mut oauth_error = None;
    let mut description = None;
    if !body.is_empty() {
        match serde_json::from_str::<Value>(body) {
            Ok(data) => {
                oauth_error = data
                    .get("error")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                description = data
                    .get("error_description")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            Err(_) => description = Some(body.to_string()),
        }
    }
    let detail = match (&oauth_error, &description) {
        (Some(error), Some(description)) => format!("{error}: {description}"),
        (Some(error), None) => error.clone(),
        (None, Some(description)) => description.clone(),
        (None, None) => status.to_string(),
    };
    OAuthResponseError {
        oauth_error,
        message: format!("{message}: {detail}"),
    }
}

async fn request_token(
    gateway: &str,
    fields: &[(&str, &str)],
    signal: &AbortSignal,
) -> Result<OAuthCredential, TokenError> {
    let client = http::client();
    let response = http::post_form(
        &client,
        &gateway_url(gateway, "/v1/oauth/token"),
        fields,
        signal,
    )
    .await
    .map_err(|error| {
        TokenError::Other(if signal.is_cancelled() {
            AuthError::Aborted
        } else {
            AuthError::Store(format!("Radius OAuth token request failed: {error}"))
        })
    })?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(TokenError::OAuth(read_error(
            status.as_u16(),
            &body,
            "Radius OAuth token request failed",
        )));
    }
    let data: Value = serde_json::from_str(&body).map_err(|error| {
        TokenError::Other(AuthError::Store(format!(
            "Invalid Radius OAuth token response: {error}"
        )))
    })?;
    let text = |key: &str| data.get(key).and_then(Value::as_str);
    let (Some(access), Some(refresh), Some(expires_in)) = (
        text("access_token"),
        text("refresh_token"),
        data.get("expires_in").and_then(Value::as_i64),
    ) else {
        return Err(TokenError::Other(AuthError::Store(
            "Radius OAuth token response is missing required fields".to_string(),
        )));
    };
    let mut credential = OAuthCredential {
        refresh: refresh.to_string(),
        access: access.to_string(),
        expires: now_ms() + expires_in * 1000 - TOKEN_EXPIRY_SKEW_MS,
        extra: Default::default(),
    };
    if let Some(scope) = text("scope") {
        credential
            .extra
            .insert("scope".to_string(), Value::String(scope.to_string()));
    }
    Ok(credential)
}

/// Fetch the browser authorization endpoint from the gateway.
async fn load_authorization_endpoint(
    gateway: &str,
    signal: &AbortSignal,
) -> Result<String, AuthError> {
    let client = http::client();
    let response = http::get(&client, &gateway_url(gateway, "/v1/oauth"), &[], signal)
        .await
        .map_err(|error| {
            AuthError::Store(format!(
                "Could not load Radius OAuth config from {gateway}: {error}"
            ))
        })?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(AuthError::Store(format!(
            "Could not load Radius OAuth config from {gateway}: {status} {body}"
        )));
    }
    serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|config| {
            config
                .get("authorizationEndpoint")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .ok_or_else(|| AuthError::Store(format!("Invalid Radius OAuth config from {gateway}")))
}

fn random_state() -> String {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).expect("OS RNG must be available on every supported target");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn login_with_browser(
    gateway: &str,
    interaction: &dyn AuthInteraction,
) -> Result<OAuthCredential, AuthError> {
    let signal = interaction.signal().cloned().unwrap_or_default();
    let authorization_endpoint = load_authorization_endpoint(gateway, &signal).await?;
    let pkce = generate_pkce();
    let state = random_state();
    let redirect_uri = format!("http://{CALLBACK_HOST}:{CALLBACK_PORT}{CALLBACK_PATH}");
    let query = encode_query(&[
        ("response_type", "code"),
        ("client_id", OAUTH_CLIENT_ID),
        ("redirect_uri", &redirect_uri),
        ("scope", OAUTH_SCOPE),
        ("code_challenge", &pkce.challenge),
        ("code_challenge_method", "S256"),
        ("handoff", "url"),
        ("state", &state),
    ]);
    let separator = if authorization_endpoint.contains('?') {
        '&'
    } else {
        '?'
    };
    let server = LocalCallbackServer::start_on_port(
        CALLBACK_HOST,
        CALLBACK_PORT,
        CALLBACK_PATH,
        Some(&state),
    )
    .await
    .map_err(AuthError::Store)?;
    interaction.notify(AuthEvent::Progress {
        message: format!("Listening for OAuth callback on {redirect_uri}"),
    });
    interaction.notify(AuthEvent::AuthUrl {
        url: format!("{authorization_endpoint}{separator}{query}"),
        instructions: Some("Continue in your browser.".to_string()),
    });
    let cancelled = async {
        if let Some(signal) = interaction.signal() {
            signal.cancelled().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    let code = tokio::select! {
        outcome = server.wait_for_code() => match outcome {
            CallbackOutcome::Code(code) => code,
            CallbackOutcome::Denied(description) => {
                return Err(AuthError::Store(format!("Radius authorization failed: {description}")))
            }
            CallbackOutcome::Cancelled => {
                return Err(AuthError::Store("OAuth callback did not complete.".to_string()))
            }
        },
        _ = cancelled => return Err(AuthError::Aborted),
    };
    request_token(
        gateway,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", OAUTH_CLIENT_ID),
            ("redirect_uri", &redirect_uri),
            ("code", &code),
            ("code_verifier", &pkce.verifier),
        ],
        &signal,
    )
    .await
    .map_err(TokenError::into_auth_error)
}

async fn login_with_device_code(
    gateway: &str,
    interaction: &dyn AuthInteraction,
) -> Result<OAuthCredential, AuthError> {
    let signal = interaction.signal().cloned().unwrap_or_default();
    let client = http::client();
    let response = http::post_form(
        &client,
        &gateway_url(gateway, "/v1/oauth/device"),
        &[("client_id", OAUTH_CLIENT_ID), ("scope", OAUTH_SCOPE)],
        &signal,
    )
    .await
    .map_err(|error| {
        AuthError::Store(format!("Radius OAuth device authorization failed: {error}"))
    })?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(AuthError::Store(
            read_error(
                status.as_u16(),
                &body,
                "Radius OAuth device authorization failed",
            )
            .message,
        ));
    }
    let data: Value = serde_json::from_str(&body)
        .map_err(|error| AuthError::Store(format!("Invalid Radius device response: {error}")))?;
    let text = |key: &str| {
        data.get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let (Some(device_code), Some(user_code), Some(verification_uri), Some(expires_in)) = (
        text("device_code"),
        text("user_code"),
        text("verification_uri"),
        data.get("expires_in")
            .and_then(Value::as_u64)
            .filter(|v| *v > 0),
    ) else {
        return Err(AuthError::Store(
            "Radius OAuth device authorization response is missing required fields".to_string(),
        ));
    };
    let interval = data.get("interval").and_then(Value::as_u64);
    interaction.notify(AuthEvent::DeviceCode {
        user_code,
        verification_uri,
        interval_seconds: interval,
        expires_in_seconds: Some(expires_in),
    });
    let gateway_owned = gateway.to_string();
    let poll_signal = signal.clone();
    let poll: Box<
        dyn FnMut() -> futures::future::BoxFuture<'static, PollStatus<OAuthCredential>> + Send,
    > = Box::new(move || {
        let gateway = gateway_owned.clone();
        let device_code = device_code.clone();
        let signal = poll_signal.clone();
        Box::pin(async move {
            let result = request_token(
                &gateway,
                &[
                    ("grant_type", DEVICE_CODE_GRANT_TYPE),
                    ("client_id", OAUTH_CLIENT_ID),
                    ("device_code", &device_code),
                ],
                &signal,
            )
            .await;
            match result {
                Ok(credential) => PollStatus::Complete(credential),
                Err(TokenError::OAuth(error)) => match error.oauth_error.as_deref() {
                    Some("authorization_pending") => PollStatus::Pending,
                    Some("slow_down") => PollStatus::SlowDown {
                        interval_seconds: None,
                    },
                    Some("expired_token") => {
                        PollStatus::Failed("Device authorization expired.".to_string())
                    }
                    Some("access_denied") => {
                        PollStatus::Failed("Device authorization was denied.".to_string())
                    }
                    _ => PollStatus::Failed(error.message),
                },
                Err(TokenError::Other(error)) => PollStatus::Failed(error.to_string()),
            }
        })
    });
    poll_device_code(PollOptions::<OAuthCredential> {
        interval_seconds: interval,
        expires_in_seconds: Some(expires_in),
        wait_before_first_poll: false,
        signal: signal.clone(),
        poll,
    })
    .await
    .map_err(|message| {
        if signal.is_cancelled() {
            AuthError::Aborted
        } else {
            AuthError::Store(message)
        }
    })
}

struct RadiusOAuth {
    gateway: String,
}

#[async_trait]
impl OAuthAuth for RadiusOAuth {
    fn name(&self) -> &str {
        "Radius"
    }

    async fn login(&self, interaction: &dyn AuthInteraction) -> Result<OAuthCredential, AuthError> {
        if interaction.signal().is_some_and(AbortSignal::is_cancelled) {
            return Err(AuthError::Aborted);
        }
        let method = interaction
            .prompt(AuthPrompt::Select {
                signal: interaction.signal().cloned(),
                message: "Sign in to Radius:".to_string(),
                options: vec![
                    AuthPromptOption {
                        id: LOGIN_METHOD_BROWSER.to_string(),
                        label: "Sign in with browser (recommended)".to_string(),
                        description: None,
                    },
                    AuthPromptOption {
                        id: LOGIN_METHOD_DEVICE_CODE.to_string(),
                        label: "Sign in with device code (when signing in from another device)"
                            .to_string(),
                        description: None,
                    },
                ],
            })
            .await?;
        match method.as_str() {
            LOGIN_METHOD_DEVICE_CODE => login_with_device_code(&self.gateway, interaction).await,
            LOGIN_METHOD_BROWSER => login_with_browser(&self.gateway, interaction).await,
            other => Err(AuthError::Store(format!(
                "Unknown Radius sign-in method: {other}"
            ))),
        }
    }

    async fn refresh(
        &self,
        credential: &OAuthCredential,
        signal: &AbortSignal,
    ) -> Result<OAuthCredential, AuthError> {
        request_token(
            &self.gateway,
            &[
                ("grant_type", "refresh_token"),
                ("client_id", OAUTH_CLIENT_ID),
                ("refresh_token", &credential.refresh),
            ],
            signal,
        )
        .await
        .map_err(TokenError::into_auth_error)
    }

    async fn to_auth(&self, credential: &OAuthCredential) -> Result<ModelAuth, AuthError> {
        Ok(ModelAuth {
            api_key: Some(credential.access.clone()),
            ..ModelAuth::default()
        })
    }
}

/// Build the OAuth implementation for `radius` against the default gateway.
pub fn radius_oauth(spec: OAuthKindSpec) -> Arc<dyn OAuthAuth> {
    let _ = spec;
    Arc::new(RadiusOAuth {
        gateway: normalize_gateway_url(DEFAULT_GATEWAY),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_urls_are_normalized() {
        assert_eq!(
            normalize_gateway_url("radius.pi.dev/"),
            "https://radius.pi.dev"
        );
        assert_eq!(
            normalize_gateway_url("HTTP://localhost:8080//"),
            "HTTP://localhost:8080"
        );
    }

    #[test]
    fn oauth_errors_keep_their_code_and_description() {
        let error = read_error(
            400,
            r#"{"error":"authorization_pending","error_description":"wait"}"#,
            "failed",
        );
        assert_eq!(error.oauth_error.as_deref(), Some("authorization_pending"));
        assert_eq!(error.message, "failed: authorization_pending: wait");
        assert_eq!(read_error(500, "", "failed").message, "failed: 500");
    }
}
