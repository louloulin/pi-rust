//! xAI (SuperGrok / X Premium) OAuth device-code flow — port of
//! `packages/ai/src/auth/oauth/xai.ts`.
//!
//! RFC 8628 against `auth.x.ai`. The access token is the `xai` provider's
//! api key (`to_auth`), so the existing Responses adapter needs no change.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use super::device_code::{poll_device_code, PollOptions, PollStatus};
use super::http;
use super::util::now_ms;
use crate::auth::types::{AuthEvent, AuthInteraction, ModelAuth, OAuthAuth, OAuthCredential};
use crate::auth::AuthError;
use crate::providers::registry::OAuthKindSpec;
use crate::types::AbortSignal;

const CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
const SCOPE: &str = "openid profile email offline_access grok-cli:access api:access";
const DEVICE_CODE_URL: &str = "https://auth.x.ai/oauth2/device/code";
const TOKEN_URL: &str = "https://auth.x.ai/oauth2/token";
/// Refresh slightly before the reported expiry.
const REFRESH_SKEW_MS: i64 = 5 * 60 * 1000;
const DEFAULT_TOKEN_LIFETIME_SECONDS: f64 = 3600.0;

struct HttpResponse {
    ok: bool,
    status: u16,
    body: Value,
}

struct DeviceCode {
    device_code: String,
    user_code: String,
    verification_uri: String,
    interval_seconds: Option<u64>,
    expires_in_seconds: u64,
}

fn required_string(body: &Value, field: &str) -> Result<String, AuthError> {
    body.get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| AuthError::Store(format!("Invalid xAI OAuth response field: {field}")))
}

fn positive_number(body: &Value, field: &str) -> Result<f64, AuthError> {
    body.get(field)
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or_else(|| AuthError::Store(format!("Invalid xAI OAuth response field: {field}")))
}

/// The verification URI is opened in the user's browser; only `https` is
/// trusted so a malicious response cannot make the opener launch something
/// else.
fn validate_verification_uri(raw: &str) -> Result<String, AuthError> {
    if raw.starts_with("https://") && raw.len() > "https://".len() {
        Ok(raw.to_string())
    } else {
        Err(AuthError::Store(
            "Untrusted verification URI in xAI OAuth response".to_string(),
        ))
    }
}

async fn post_form(
    url: &str,
    fields: &[(&str, &str)],
    signal: &AbortSignal,
) -> Result<HttpResponse, AuthError> {
    let client = http::client();
    let response = http::post_form(&client, url, fields, signal)
        .await
        .map_err(|error| {
            if signal.is_cancelled() {
                AuthError::Aborted
            } else {
                AuthError::Store(format!("xAI OAuth request failed: {error}"))
            }
        })?;
    let status = response.status();
    let body = match response.json::<Value>().await {
        Ok(value) if value.is_object() => value,
        Ok(_) => Value::Object(Default::default()),
        Err(_) if signal.is_cancelled() => return Err(AuthError::Aborted),
        Err(_) => {
            return Err(AuthError::Store(format!(
                "xAI OAuth returned invalid JSON (HTTP {})",
                status.as_u16()
            )))
        }
    };
    Ok(HttpResponse {
        ok: status.is_success(),
        status: status.as_u16(),
        body,
    })
}

fn request_failure(action: &str, response: &HttpResponse) -> String {
    let text = |key: &str| response.body.get(key).and_then(Value::as_str);
    let detail = [text("error"), text("error_description")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(": ");
    let suffix = if detail.is_empty() {
        String::new()
    } else {
        format!(": {detail}")
    };
    format!(
        "xAI OAuth {action} failed (HTTP {}){suffix}",
        response.status
    )
}

fn parse_device_code(body: &Value) -> Result<DeviceCode, AuthError> {
    // RFC 8628 allows interval 0; fall back to the poller's default.
    let interval_seconds = body
        .get("interval")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0)
        .map(|value| value as u64);
    let complete = body
        .get("verification_uri_complete")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(validate_verification_uri)
        .transpose()?;
    let verification_uri = validate_verification_uri(&required_string(body, "verification_uri")?)?;
    Ok(DeviceCode {
        device_code: required_string(body, "device_code")?,
        user_code: required_string(body, "user_code")?,
        verification_uri: complete.unwrap_or(verification_uri),
        interval_seconds,
        expires_in_seconds: positive_number(body, "expires_in")? as u64,
    })
}

fn credential_from_token_response(
    body: &Value,
    previous_refresh: Option<&str>,
) -> Result<OAuthCredential, AuthError> {
    let access = required_string(body, "access_token")?;
    // xAI may omit `refresh_token` on refresh when the token is not rotated.
    let refresh = match (body.get("refresh_token"), previous_refresh) {
        (None, Some(previous)) => previous.to_string(),
        _ => required_string(body, "refresh_token")?,
    };
    let expires_in = if body.get("expires_in").is_none() {
        DEFAULT_TOKEN_LIFETIME_SECONDS
    } else {
        positive_number(body, "expires_in")?
    };
    Ok(OAuthCredential {
        refresh,
        access,
        expires: now_ms() + (expires_in * 1000.0) as i64 - REFRESH_SKEW_MS,
        extra: Default::default(),
    })
}

async fn poll_for_tokens(
    device: &DeviceCode,
    signal: &AbortSignal,
) -> Result<OAuthCredential, AuthError> {
    let device_code = device.device_code.clone();
    let poll_signal = signal.clone();
    let poll: Box<
        dyn FnMut() -> futures::future::BoxFuture<'static, PollStatus<OAuthCredential>> + Send,
    > = Box::new(move || {
        let device_code = device_code.clone();
        let signal = poll_signal.clone();
        Box::pin(async move {
            let response = match post_form(
                TOKEN_URL,
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("client_id", CLIENT_ID),
                    ("device_code", &device_code),
                ],
                &signal,
            )
            .await
            {
                Ok(response) => response,
                Err(error) => return PollStatus::Failed(error.to_string()),
            };
            if response.ok {
                return match credential_from_token_response(&response.body, None) {
                    Ok(credential) => PollStatus::Complete(credential),
                    Err(error) => PollStatus::Failed(error.to_string()),
                };
            }
            match response.body.get("error").and_then(Value::as_str) {
                Some("authorization_pending") => PollStatus::Pending,
                Some("slow_down") => PollStatus::SlowDown {
                    interval_seconds: response
                        .body
                        .get("interval")
                        .and_then(Value::as_f64)
                        .filter(|value| *value > 0.0)
                        .map(|value| value as u64),
                },
                Some("access_denied" | "authorization_denied") => {
                    PollStatus::Failed("xAI device authorization was denied".to_string())
                }
                Some("expired_token") => PollStatus::Failed("xAI device code expired".to_string()),
                _ => PollStatus::Failed(request_failure("device token polling", &response)),
            }
        })
    });
    poll_device_code(PollOptions::<OAuthCredential> {
        interval_seconds: device.interval_seconds,
        expires_in_seconds: Some(device.expires_in_seconds),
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

struct XaiOAuth;

#[async_trait]
impl OAuthAuth for XaiOAuth {
    fn name(&self) -> &str {
        "xAI (Grok/X subscription)"
    }

    fn is_subscription(&self) -> bool {
        true
    }

    fn login_label(&self) -> Option<&str> {
        Some("Sign in with SuperGrok or X Premium")
    }

    async fn login(&self, interaction: &dyn AuthInteraction) -> Result<OAuthCredential, AuthError> {
        let signal = interaction.signal().cloned().unwrap_or_default();
        if signal.is_cancelled() {
            return Err(AuthError::Aborted);
        }
        let response = post_form(
            DEVICE_CODE_URL,
            &[
                ("client_id", CLIENT_ID),
                ("scope", SCOPE),
                ("referrer", "pi"),
            ],
            &signal,
        )
        .await?;
        if !response.ok {
            return Err(AuthError::Store(request_failure(
                "device authorization",
                &response,
            )));
        }
        let device = parse_device_code(&response.body)?;
        interaction.notify(AuthEvent::DeviceCode {
            user_code: device.user_code.clone(),
            verification_uri: device.verification_uri.clone(),
            interval_seconds: device.interval_seconds,
            expires_in_seconds: Some(device.expires_in_seconds),
        });
        poll_for_tokens(&device, &signal).await
    }

    async fn refresh(
        &self,
        credential: &OAuthCredential,
        signal: &AbortSignal,
    ) -> Result<OAuthCredential, AuthError> {
        let response = post_form(
            TOKEN_URL,
            &[
                ("grant_type", "refresh_token"),
                ("client_id", CLIENT_ID),
                ("refresh_token", &credential.refresh),
            ],
            signal,
        )
        .await?;
        if !response.ok {
            return Err(AuthError::Store(request_failure(
                "token refresh",
                &response,
            )));
        }
        credential_from_token_response(&response.body, Some(&credential.refresh))
    }

    async fn to_auth(&self, credential: &OAuthCredential) -> Result<ModelAuth, AuthError> {
        Ok(ModelAuth {
            api_key: Some(credential.access.clone()),
            ..ModelAuth::default()
        })
    }
}

/// Build the OAuth implementation for `xai` (always a device-code grant).
pub fn xai_oauth(spec: OAuthKindSpec) -> Arc<dyn OAuthAuth> {
    let _ = spec;
    Arc::new(XaiOAuth)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn device_code_requires_https_uris() {
        let ok = json!({
            "device_code": "d", "user_code": "u", "expires_in": 600,
            "verification_uri": "https://x.ai/device",
            "verification_uri_complete": "https://x.ai/device?c=u",
        });
        let device = parse_device_code(&ok).unwrap();
        assert_eq!(device.verification_uri, "https://x.ai/device?c=u");
        let bad = json!({
            "device_code": "d", "user_code": "u", "expires_in": 600,
            "verification_uri": "file:///etc/passwd",
        });
        assert!(parse_device_code(&bad).is_err());
    }

    #[test]
    fn refresh_keeps_the_previous_refresh_token_when_not_rotated() {
        let body = json!({"access_token": "a", "expires_in": 60});
        let credential = credential_from_token_response(&body, Some("old")).unwrap();
        assert_eq!(credential.refresh, "old");
        assert!(credential_from_token_response(&body, None).is_err());
    }
}
