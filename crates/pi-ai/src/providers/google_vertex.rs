//! Google Vertex AI provider.
//!
//! Port of `packages/ai/src/api/google-vertex.ts`. Vertex speaks the same
//! `generateContent` wire format as the Gemini Developer API, so the request
//! body ([`GoogleProvider::build_request`]) and the SSE parser
//! ([`super::google::parse_sse`]) are shared with [`super::google`]. What
//! differs is where the request goes and how it is authenticated:
//!
//! | mode        | credential                       | URL                                                                                   |
//! |-------------|----------------------------------|---------------------------------------------------------------------------------------|
//! | API key     | `GOOGLE_CLOUD_API_KEY` (express) | `https://aiplatform.googleapis.com/v1/publishers/google/models/{m}:streamGenerateContent` + `x-goog-api-key` |
//! | ADC         | access token from Application Default Credentials | `https://{location}-aiplatform.googleapis.com/v1/projects/{p}/locations/{l}/publishers/google/models/{m}:streamGenerateContent` + `Authorization: Bearer` |
//!
//! Project and location come from `GOOGLE_CLOUD_PROJECT` / `GCLOUD_PROJECT`
//! and `GOOGLE_CLOUD_LOCATION`, read when the request is made (as upstream
//! does through `getProviderEnvValue`).
//!
//! # ADC
//!
//! The credentials file is `GOOGLE_APPLICATION_CREDENTIALS`, else
//! `~/.config/gcloud/application_default_credentials.json`. Two file types
//! are supported:
//!
//! * `authorized_user` (from `gcloud auth application-default login`): the
//!   refresh token is exchanged at `oauth2.googleapis.com/token`.
//! * `service_account`: a self-signed RS256 JWT (scope `cloud-platform`) is
//!   exchanged at the key's `token_uri` (`urn:ietf:params:oauth:grant-type:jwt-bearer`).
//!
//! Other types (`external_account` workload identity, the GCE metadata
//! server) are not supported and report a clear error. Tokens are cached
//! in-process until a minute before they expire.
//!
//! # Deliberate differences from the TypeScript implementation
//!
//! * Upstream delegates to the `@google/genai` SDK; this port builds the URL
//!   itself. A custom base URL (no `{location}` placeholder) is treated as the
//!   `publishers/google` collection root, mirroring the SDK's
//!   `baseUrlResourceScope: COLLECTION`; the path under it was not checked
//!   against a live gateway.
//! * A project/location stored in a credential's `env` is not consulted; only
//!   the process environment is.

#![allow(missing_docs)]

use async_trait::async_trait;
use pi_protocol::{Context, Model};

use super::google::GoogleProvider;
use crate::stream::AssistantMessageEventStream;
use crate::types::{SimpleStreamOptions, StreamError};
use crate::StreamFn;

/// Default Vertex host for a regional endpoint is `{location}-aiplatform…`.
pub const DEFAULT_BASE_URL: &str = "https://{location}-aiplatform.googleapis.com";

/// Marker the registry hands the adapter when ADC (not a key) authenticates.
pub const ADC_CREDENTIALS_MARKER: &str = "gcp-vertex-credentials";

const API_VERSION: &str = "v1";
const EXPRESS_HOST: &str = "https://aiplatform.googleapis.com";

/// Google Vertex AI provider.
#[derive(Debug, Clone)]
pub struct GoogleVertexProvider {
    /// A Vertex API key, or [`ADC_CREDENTIALS_MARKER`] / empty to use ADC.
    pub api_key: String,
    /// Base URL template; `{location}` is substituted per request.
    pub base_url: String,
}

impl GoogleVertexProvider {
    /// Provider using the default regional host.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self::with_base_url(api_key, DEFAULT_BASE_URL)
    }

    /// Provider with an explicit base URL (template or custom gateway).
    pub fn with_base_url(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: base_url.into(),
        }
    }

    /// The API key if one was configured (not the ADC marker or a
    /// `<placeholder>`), upstream `resolveApiKey`.
    pub fn explicit_api_key(&self) -> Option<&str> {
        let key = self.api_key.trim();
        let placeholder = key.starts_with('<') && key.ends_with('>') && key.len() > 2;
        (!key.is_empty() && key != ADC_CREDENTIALS_MARKER && !placeholder).then_some(key)
    }
}

/// A non-empty environment value (`getProviderEnvValue`): the request's
/// provider-scoped `env` first, then the process environment.
fn env_value(name: &str, env: Option<&crate::auth::types::ProviderEnv>) -> Option<String> {
    crate::utils::provider_env::get_provider_env_value(name, env)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn custom_base_url(base_url: &str) -> Option<&str> {
    let trimmed = base_url.trim().trim_end_matches('/');
    (!trimmed.is_empty() && !trimmed.contains("{location}")).then_some(trimmed)
}

/// Whether a URL path already contains a `v1` / `v1beta1`-style segment.
fn base_url_includes_api_version(base_url: &str) -> bool {
    let rest = base_url
        .split_once("://")
        .map_or(base_url, |(_, rest)| rest);
    let path = rest.split_once('/').map_or("", |(_, path)| path);
    path.split('/').any(|part| {
        let Some(digits) = part.strip_prefix('v') else {
            return false;
        };
        let (number, suffix) = digits.split_at(
            digits
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(digits.len()),
        );
        !number.is_empty()
            && (suffix.is_empty()
                || suffix
                    .strip_prefix("beta")
                    .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit())))
    })
}

/// The `streamGenerateContent` URL for the request.
///
/// `project` and `location` are only consulted in ADC mode.
pub fn stream_url(
    base_url: &str,
    api_key_mode: bool,
    project: Option<&str>,
    location: Option<&str>,
    model_id: &str,
) -> Result<String, StreamError> {
    let model = super::google::urlencode(model_id);
    let action = format!("models/{model}:streamGenerateContent?alt=sse");
    if let Some(custom) = custom_base_url(base_url) {
        // Custom base URLs point at the `publishers/google` collection.
        let version = if base_url_includes_api_version(custom) {
            String::new()
        } else {
            format!("/{API_VERSION}")
        };
        return Ok(format!("{custom}{version}/{action}"));
    }
    if api_key_mode {
        return Ok(format!(
            "{EXPRESS_HOST}/{API_VERSION}/publishers/google/{action}"
        ));
    }
    let project = project.ok_or_else(|| {
        StreamError::Malformed(
            "Vertex AI requires a project ID. Set GOOGLE_CLOUD_PROJECT/GCLOUD_PROJECT.".into(),
        )
    })?;
    let location = location.ok_or_else(|| {
        StreamError::Malformed("Vertex AI requires a location. Set GOOGLE_CLOUD_LOCATION.".into())
    })?;
    let host = if location == "global" {
        EXPRESS_HOST.to_string()
    } else {
        format!("https://{location}-aiplatform.googleapis.com")
    };
    Ok(format!(
        "{host}/{API_VERSION}/projects/{project}/locations/{location}/publishers/google/{action}"
    ))
}

#[async_trait]
impl StreamFn for GoogleVertexProvider {
    async fn stream_simple(
        &self,
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let body = GoogleProvider::build_request(model, ctx, options)?;

        #[cfg(not(target_arch = "wasm32"))]
        {
            use futures::TryStreamExt;

            let api_key = self.explicit_api_key();
            let env = options.env.as_ref();
            let project =
                env_value("GOOGLE_CLOUD_PROJECT", env).or_else(|| env_value("GCLOUD_PROJECT", env));
            let location = env_value("GOOGLE_CLOUD_LOCATION", env);
            let url = stream_url(
                &self.base_url,
                api_key.is_some(),
                project.as_deref(),
                location.as_deref(),
                &model.id,
            )?;
            let mut request = crate::http::client_for(options)
                .post(&url)
                .header(
                    reqwest::header::USER_AGENT,
                    crate::utils::pi_user_agent::get_pi_user_agent(),
                )
                .header("content-type", "application/json")
                .header("accept", "text/event-stream");
            match api_key {
                Some(key) => request = request.header("x-goog-api-key", key),
                None => {
                    let token = adc::access_token(env).await?;
                    request = request.bearer_auth(token.value);
                    if let Some(quota) = token.quota_project {
                        request = request.header("x-goog-user-project", quota);
                    }
                }
            }
            let request = crate::http::with_attribution_headers(
                request,
                &model.provider.0,
                &self.base_url,
                options,
            );
            let request = crate::http::with_option_headers(request, &options.headers);
            let response = crate::http::send_json(request, &body, model, options, false).await?;
            let status = response.status();
            if !status.is_success() {
                let hint = crate::retry::retry_hint_from_headers(response.headers());
                let text = response.text().await.unwrap_or_default();
                return Err(StreamError::provider_with_hint(
                    status.as_u16(),
                    crate::utils::error_body::truncate_provider_error_body(&text),
                    hint,
                ));
            }
            let mapped = response.bytes_stream().map_err(StreamError::Transport);
            Ok(super::google::parse_sse(Box::pin(mapped), model.id.clone()))
        }

        #[cfg(target_arch = "wasm32")]
        {
            let _ = body;
            Err(StreamError::Malformed(
                "GoogleVertexProvider is not implemented for wasm32-unknown-unknown".into(),
            ))
        }
    }
}

/// Application Default Credentials -> OAuth access token.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod adc {
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    use rsa::pkcs1::DecodeRsaPrivateKey;
    use rsa::pkcs8::DecodePrivateKey;
    use rsa::{Pkcs1v15Sign, RsaPrivateKey};
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};

    use crate::types::StreamError;

    const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
    const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
    /// Renew a token this long before it expires.
    const EXPIRY_SKEW: Duration = Duration::from_secs(60);

    /// An access token and the quota project to bill, if the file names one.
    #[derive(Clone)]
    pub struct AccessToken {
        pub value: String,
        pub quota_project: Option<String>,
    }

    static CACHE: Mutex<Option<(PathBuf, AccessToken, Instant)>> = Mutex::new(None);

    /// Path of the ADC credentials file: `GOOGLE_APPLICATION_CREDENTIALS`,
    /// else the gcloud default.
    pub fn credentials_path(env: Option<&crate::auth::types::ProviderEnv>) -> Option<PathBuf> {
        if let Some(explicit) = crate::utils::provider_env::get_provider_env_value(
            "GOOGLE_APPLICATION_CREDENTIALS",
            env,
        )
        .filter(|path| !path.trim().is_empty())
        {
            return Some(PathBuf::from(explicit));
        }
        default_credentials_path()
    }

    /// `~/.config/gcloud/application_default_credentials.json`
    /// (`%APPDATA%\gcloud\…` on Windows).
    pub fn default_credentials_path() -> Option<PathBuf> {
        if cfg!(windows) {
            let appdata = std::env::var_os("APPDATA")?;
            return Some(
                PathBuf::from(appdata)
                    .join("gcloud")
                    .join("application_default_credentials.json"),
            );
        }
        let config = std::env::var_os("CLOUDSDK_CONFIG")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join(".config").join("gcloud"))
            })?;
        Some(config.join("application_default_credentials.json"))
    }

    fn fail(message: impl Into<String>) -> StreamError {
        StreamError::Malformed(message.into())
    }

    /// An access token for the current ADC file, from cache when fresh.
    pub async fn access_token(
        env: Option<&crate::auth::types::ProviderEnv>,
    ) -> Result<AccessToken, StreamError> {
        let path = credentials_path(env).ok_or_else(|| {
            fail("Google Application Default Credentials not found: set GOOGLE_APPLICATION_CREDENTIALS or run `gcloud auth application-default login`")
        })?;
        if let Ok(guard) = CACHE.lock() {
            if let Some((cached_path, token, expires)) = guard.as_ref() {
                if *cached_path == path && Instant::now() + EXPIRY_SKEW < *expires {
                    return Ok(token.clone());
                }
            }
        }
        let text = tokio::fs::read_to_string(&path).await.map_err(|error| {
            fail(format!(
                "Could not read Google credentials file {}: {error}",
                path.display()
            ))
        })?;
        let file: Value = serde_json::from_str(&text)
            .map_err(|error| fail(format!("Invalid Google credentials file: {error}")))?;
        let (token, lifetime) = exchange(&file).await?;
        if let Ok(mut guard) = CACHE.lock() {
            *guard = Some((path, token.clone(), Instant::now() + lifetime));
        }
        Ok(token)
    }

    async fn exchange(file: &Value) -> Result<(AccessToken, Duration), StreamError> {
        let text = |key: &str| {
            file.get(key)
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
        };
        let quota_project = text("quota_project_id").map(str::to_string);
        let (token_uri, form): (String, Vec<(&str, String)>) = match text("type") {
            Some("authorized_user") => (
                text("token_uri").unwrap_or(DEFAULT_TOKEN_URI).to_string(),
                vec![
                    ("grant_type", "refresh_token".to_string()),
                    ("client_id", text("client_id").unwrap_or_default().to_string()),
                    (
                        "client_secret",
                        text("client_secret").unwrap_or_default().to_string(),
                    ),
                    (
                        "refresh_token",
                        text("refresh_token").unwrap_or_default().to_string(),
                    ),
                ],
            ),
            Some("service_account") => {
                let token_uri = text("token_uri").unwrap_or(DEFAULT_TOKEN_URI).to_string();
                let email = text("client_email")
                    .ok_or_else(|| fail("Service account file has no client_email"))?;
                let key = text("private_key")
                    .ok_or_else(|| fail("Service account file has no private_key"))?;
                let jwt = signed_jwt(email, key, &token_uri, now_secs())?;
                (
                    token_uri,
                    vec![
                        (
                            "grant_type",
                            "urn:ietf:params:oauth:grant-type:jwt-bearer".to_string(),
                        ),
                        ("assertion", jwt),
                    ],
                )
            }
            other => {
                return Err(fail(format!(
                    "Unsupported Google credentials type {}: only authorized_user and service_account are supported",
                    other.unwrap_or("(missing)")
                )))
            }
        };
        let response = crate::http::client()
            .post(&token_uri)
            .form(&form)
            .send()
            .await?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(fail(format!(
                "Google token request failed (HTTP {}): {}",
                status.as_u16(),
                crate::utils::error_body::truncate_provider_error_body(&body)
            )));
        }
        let parsed: Value = serde_json::from_str(&body)
            .map_err(|error| fail(format!("Invalid Google token response: {error}")))?;
        let value = parsed
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| fail("Google token response has no access_token"))?
            .to_string();
        let expires_in = parsed
            .get("expires_in")
            .and_then(Value::as_u64)
            .unwrap_or(3600);
        Ok((
            AccessToken {
                value,
                quota_project,
            },
            Duration::from_secs(expires_in),
        ))
    }

    fn now_secs() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    /// A one-hour RS256 JWT assertion for the service-account grant.
    pub(crate) fn signed_jwt(
        client_email: &str,
        private_key_pem: &str,
        audience: &str,
        issued_at: u64,
    ) -> Result<String, StreamError> {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = URL_SAFE_NO_PAD.encode(
            json!({
                "iss": client_email,
                "scope": SCOPE,
                "aud": audience,
                "iat": issued_at,
                "exp": issued_at + 3600,
            })
            .to_string()
            .as_bytes(),
        );
        let signing_input = format!("{header}.{claims}");
        let key = RsaPrivateKey::from_pkcs8_pem(private_key_pem)
            .or_else(|_| RsaPrivateKey::from_pkcs1_pem(private_key_pem))
            .map_err(|error| fail(format!("Invalid service account private key: {error}")))?;
        let digest = Sha256::digest(signing_input.as_bytes());
        let signature = key
            .sign(Pkcs1v15Sign::new::<Sha256>(), &digest)
            .map_err(|error| fail(format!("Could not sign service account JWT: {error}")))?;
        Ok(format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature)
        ))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn unsupported_credential_types_are_rejected() {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("runtime");
            let error = runtime
                .block_on(exchange(&json!({"type": "external_account"})))
                .err()
                .expect("error");
            assert!(error.to_string().contains("external_account"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_key_markers_are_not_keys() {
        assert!(GoogleVertexProvider::new("gcp-vertex-credentials")
            .explicit_api_key()
            .is_none());
        assert!(GoogleVertexProvider::new("<authenticated>")
            .explicit_api_key()
            .is_none());
        assert!(GoogleVertexProvider::new("").explicit_api_key().is_none());
        assert_eq!(
            GoogleVertexProvider::new(" AIza ").explicit_api_key(),
            Some("AIza")
        );
    }

    #[test]
    fn adc_urls_are_regional_and_project_scoped() {
        let url = stream_url(
            DEFAULT_BASE_URL,
            false,
            Some("proj"),
            Some("us-central1"),
            "gemini-2.5-pro",
        )
        .unwrap();
        assert_eq!(
            url,
            "https://us-central1-aiplatform.googleapis.com/v1/projects/proj/locations/us-central1/publishers/google/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );
        assert!(stream_url(DEFAULT_BASE_URL, false, None, Some("x"), "m").is_err());
        assert!(stream_url(DEFAULT_BASE_URL, false, Some("p"), None, "m").is_err());
    }

    #[test]
    fn api_key_mode_uses_the_express_host() {
        let url = stream_url(DEFAULT_BASE_URL, true, None, None, "gemini-2.5-flash").unwrap();
        assert_eq!(
            url,
            "https://aiplatform.googleapis.com/v1/publishers/google/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
        );
    }

    #[test]
    fn custom_base_urls_are_collection_roots() {
        let url = stream_url("https://gw.example/v1beta1/", false, None, None, "m").unwrap();
        assert_eq!(
            url,
            "https://gw.example/v1beta1/models/m:streamGenerateContent?alt=sse"
        );
        let url = stream_url("https://gw.example", true, None, None, "m").unwrap();
        assert_eq!(
            url,
            "https://gw.example/v1/models/m:streamGenerateContent?alt=sse"
        );
    }
}
