//! Meta Model API OAuth flow — port of `packages/ai/src/auth/oauth/meta.ts`.
//!
//! RFC 8628 device authorization against `auth.meta.com`. Meta splits
//! identity from API access: the identity token is not accepted for
//! inference, so it is exchanged for a Model API key at the Muse Code
//! key-mint endpoint (keys live about a day). The identity token is stored
//! as `refresh` and the minted key as `access`, so the standard OAuth
//! scheduler re-mints the key when it expires. The identity token itself is
//! not renewable: a 401/403 from the mint endpoint means the session is dead
//! and the user must sign in again.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;

use super::device_code::{poll_device_code, PollOptions, PollStatus};
use super::http;
use super::util::now_ms;
use crate::auth::types::{AuthEvent, AuthInteraction, ModelAuth, OAuthAuth, OAuthCredential};
use crate::auth::AuthError;
use crate::providers::registry::OAuthKindSpec;
use crate::types::AbortSignal;

/// Muse Code CLI client id.
const CLIENT_ID: &str = "1031625952748946";
const DEVICE_AUTHORIZATION_URL: &str = "https://auth.meta.com/oidc/device/authorization/";
const DEVICE_TOKEN_URL: &str = "https://auth.meta.com/oidc/device/token/";
const API_KEY_MINT_URL: &str = "https://api.meta.ai/muse-code/key";
const API_KEY_LIFETIME_MS: i64 = 24 * 60 * 60 * 1000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

struct DeviceAuthorization {
    device_code: String,
    user_code: String,
    verification_uri: String,
    interval_seconds: Option<u64>,
    expires_in_seconds: Option<u64>,
}

fn error_detail(json: Option<&Value>) -> String {
    for key in ["error_description", "detail", "message", "error"] {
        if let Some(value) = json
            .and_then(|json| json.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return format!(": {value}");
        }
    }
    String::new()
}

/// The verification URI is opened in the user's browser; only http(s) URLs
/// are trusted.
fn trusted_http_url(value: Option<&Value>) -> Option<String> {
    let value = value?.as_str()?;
    (value.starts_with("https://") || value.starts_with("http://")).then(|| value.to_string())
}

fn positive_seconds(value: Option<&Value>) -> Option<u64> {
    value
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0)
        .map(|value| value as u64)
}

/// POST `request` with the shared timeout; returns `(status, JSON body)`.
async fn send(
    request: reqwest::RequestBuilder,
    signal: &AbortSignal,
) -> Result<(u16, Option<Value>), AuthError> {
    let response = tokio::time::timeout(REQUEST_TIMEOUT, request.send())
        .await
        .map_err(|_| AuthError::Store("Meta request timed out".to_string()))?
        .map_err(|error| {
            if signal.is_cancelled() {
                AuthError::Aborted
            } else {
                AuthError::Store(format!("Meta request failed: {error}"))
            }
        })?;
    let status = response.status().as_u16();
    Ok((
        status,
        response.json::<Value>().await.ok().filter(Value::is_object),
    ))
}

async fn start_device_authorization(
    signal: &AbortSignal,
) -> Result<DeviceAuthorization, AuthError> {
    let request = http::client()
        .post(DEVICE_AUTHORIZATION_URL)
        .header("Accept", "application/json")
        .form(&[("client_id", CLIENT_ID)]);
    let (status, json) = send(request, signal).await?;
    if !(200..300).contains(&status) {
        return Err(AuthError::Store(format!(
            "Meta device authorization failed with status {status}{}",
            error_detail(json.as_ref())
        )));
    }
    let field = |name: &str| {
        json.as_ref()
            .and_then(|json| json.get(name))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let verification_uri = trusted_http_url(
        json.as_ref()
            .and_then(|j| j.get("verification_uri_complete")),
    )
    .or_else(|| trusted_http_url(json.as_ref().and_then(|j| j.get("verification_uri"))));
    match (field("device_code"), field("user_code"), verification_uri) {
        (Some(device_code), Some(user_code), Some(verification_uri)) => Ok(DeviceAuthorization {
            device_code,
            user_code,
            verification_uri,
            interval_seconds: positive_seconds(json.as_ref().and_then(|j| j.get("interval"))),
            expires_in_seconds: positive_seconds(json.as_ref().and_then(|j| j.get("expires_in"))),
        }),
        _ => Err(AuthError::Store(format!(
            "Invalid Meta device authorization response: {}",
            json.map(|json| json.to_string()).unwrap_or_default()
        ))),
    }
}

async fn poll_for_identity_token(
    device: &DeviceAuthorization,
    signal: &AbortSignal,
) -> Result<String, AuthError> {
    let device_code = device.device_code.clone();
    let poll_signal = signal.clone();
    let poll: Box<dyn FnMut() -> futures::future::BoxFuture<'static, PollStatus<String>> + Send> =
        Box::new(move || {
            let device_code = device_code.clone();
            let signal = poll_signal.clone();
            Box::pin(async move {
                let request = http::client()
                    .post(DEVICE_TOKEN_URL)
                    .header("Accept", "application/json")
                    .form(&[
                        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                        ("device_code", device_code.as_str()),
                        ("client_id", CLIENT_ID),
                    ]);
                let (status, json) = match send(request, &signal).await {
                    Ok(result) => result,
                    Err(error) => return PollStatus::Failed(error.to_string()),
                };
                let token = json
                    .as_ref()
                    .and_then(|json| json.get("access_token"))
                    .and_then(Value::as_str)
                    .filter(|token| !token.is_empty());
                if (200..300).contains(&status) {
                    if let Some(token) = token {
                        return PollStatus::Complete(token.to_string());
                    }
                }
                match json
                    .as_ref()
                    .and_then(|json| json.get("error"))
                    .and_then(Value::as_str)
                {
                    Some("authorization_pending") => PollStatus::Pending,
                    Some("slow_down") => PollStatus::SlowDown {
                        interval_seconds: positive_seconds(
                            json.as_ref().and_then(|json| json.get("interval")),
                        ),
                    },
                    Some("access_denied") => PollStatus::Failed("Meta login was denied.".into()),
                    Some("expired_token") => PollStatus::Failed(
                        "Meta device authorization expired. Please restart login.".into(),
                    ),
                    _ => PollStatus::Failed(format!(
                        "Meta device token request failed with status {status}{}",
                        error_detail(json.as_ref())
                    )),
                }
            })
        });
    poll_device_code(PollOptions::<String> {
        interval_seconds: device.interval_seconds,
        expires_in_seconds: device.expires_in_seconds,
        wait_before_first_poll: true,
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

/// Exchange an identity token for a Model API key (valid about a day).
async fn mint_api_key(
    identity_token: &str,
    signal: &AbortSignal,
) -> Result<OAuthCredential, AuthError> {
    let request = http::client()
        .post(API_KEY_MINT_URL)
        .header("Accept", "application/json")
        .header("Authorization", format!("Bearer {identity_token}"))
        .header("Content-Type", "application/json")
        .header("x-api-version", "1.0.0")
        .body("{}");
    let (status, json) = send(request, signal).await?;
    if status == 401 || status == 403 {
        // The identity token is not renewable; only a fresh device flow helps.
        return Err(AuthError::Store(format!(
            "Meta session expired (status {status}). Run `/login meta` to sign in again.{}",
            error_detail(json.as_ref())
        )));
    }
    if !(200..300).contains(&status) {
        return Err(AuthError::Store(format!(
            "Meta API key mint failed with status {status}{}",
            error_detail(json.as_ref())
        )));
    }
    let api_key = json
        .as_ref()
        .and_then(|json| json.get("api_key"))
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty());
    match api_key {
        Some(api_key) => Ok(OAuthCredential {
            refresh: identity_token.to_string(),
            access: api_key.to_string(),
            expires: now_ms() + API_KEY_LIFETIME_MS,
            extra: Default::default(),
        }),
        None => {
            let action = trusted_http_url(json.as_ref().and_then(|json| json.get("action_url")));
            Err(AuthError::Store(format!(
                "Meta did not issue an API key.{}",
                action
                    .map(|url| format!(" Complete setup at {url}"))
                    .unwrap_or_default()
            )))
        }
    }
}

struct MetaOAuth;

#[async_trait]
impl OAuthAuth for MetaOAuth {
    fn name(&self) -> &str {
        "Meta (Muse subscription)"
    }

    fn is_subscription(&self) -> bool {
        true
    }

    fn login_label(&self) -> Option<&str> {
        Some("Sign in with Meta")
    }

    async fn login(&self, interaction: &dyn AuthInteraction) -> Result<OAuthCredential, AuthError> {
        let signal = interaction.signal().cloned().unwrap_or_default();
        if signal.is_cancelled() {
            return Err(AuthError::Aborted);
        }
        let device = start_device_authorization(&signal).await?;
        interaction.notify(AuthEvent::DeviceCode {
            user_code: device.user_code.clone(),
            verification_uri: device.verification_uri.clone(),
            interval_seconds: device.interval_seconds,
            expires_in_seconds: device.expires_in_seconds,
        });
        let identity_token = poll_for_identity_token(&device, &signal).await?;
        interaction.notify(AuthEvent::Progress {
            message: "Enabling Meta Model API access...".to_string(),
        });
        mint_api_key(&identity_token, &signal).await
    }

    async fn refresh(
        &self,
        credential: &OAuthCredential,
        signal: &AbortSignal,
    ) -> Result<OAuthCredential, AuthError> {
        mint_api_key(&credential.refresh, signal).await
    }

    async fn to_auth(&self, credential: &OAuthCredential) -> Result<ModelAuth, AuthError> {
        Ok(ModelAuth {
            api_key: Some(credential.access.clone()),
            ..ModelAuth::default()
        })
    }
}

/// Build the OAuth implementation for `meta` (always a device-code grant).
pub fn meta_oauth(spec: OAuthKindSpec) -> Arc<dyn OAuthAuth> {
    let _ = spec;
    Arc::new(MetaOAuth)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_http_urls_are_trusted() {
        assert!(trusted_http_url(Some(&json!("https://meta.com/x"))).is_some());
        assert!(trusted_http_url(Some(&json!("javascript:alert(1)"))).is_none());
        assert!(trusted_http_url(None).is_none());
    }

    #[test]
    fn error_detail_prefers_the_description() {
        let body = json!({"error": "bad", "error_description": " why "});
        assert_eq!(error_detail(Some(&body)), ": why");
        assert_eq!(error_detail(None), "");
    }
}
