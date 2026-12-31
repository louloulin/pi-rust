//! OAuth for remote MCP servers. Port of `extensions/mcp/oauth.ts` and the
//! parts of `packages/mcp/src/oauth/*` pi uses.
//!
//! Connections never start a browser flow on their own: they send the
//! stored access token and, after a 401, try the stored refresh token. When
//! that is not possible they fail with [`McpError::SignInRequired`] and the
//! user signs in (`/mcp login` or `pi mcp login`), which runs the
//! authorization code flow with PKCE, dynamic client registration (or a
//! Client ID Metadata Document) and a loopback callback.
//!
//! Credentials live in `<agent dir>/mcp-auth.json`, keyed by server name and
//! URL, in the same shape the TypeScript implementation writes.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use super::config::{mcp_namespace, OAuthConfig};
use super::protocol::{McpError, LATEST_PROTOCOL_VERSION};
use super::transport::AuthProvider;

const CALLBACK_HOST: &str = "127.0.0.1";
const CALLBACK_PATH: &str = "/callback";
const CLIENT_METADATA_BASE_URL: &str = "https://pi.dev/oauth";
const FALLBACK_REDIRECT_URL: &str = "http://127.0.0.1/callback";
const REFRESH_SKEW_MS: f64 = 30_000.0;
const OAUTH_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1")
}

/// Normalized URL (WHATWG serialization, like `String(new URL(url))`).
fn normalize_url(url: &str) -> String {
    url::Url::parse(url)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| url.to_string())
}

// ---------------------------------------------------------------------------
// Stored state
// ---------------------------------------------------------------------------

/// Tokens of a grant.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OAuthTokens {
    /// Access token.
    pub access_token: String,
    /// Token type.
    #[serde(default = "bearer")]
    pub token_type: String,
    /// Lifetime in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<f64>,
    /// Granted scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Refresh token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// OpenID id token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
}

fn bearer() -> String {
    "Bearer".to_string()
}

/// Per-server OAuth state (`McpOAuthState`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthState {
    /// Normalized server URL the state belongs to.
    pub server_url: String,
    /// Client registration (`client_id`, `client_secret`, `redirect_uris`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_information: Option<Value>,
    /// Tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<OAuthTokens>,
    /// Expiry of the access token, ms since the epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_expire_at: Option<f64>,
    /// PKCE verifier of a pending sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_verifier: Option<String>,
    /// `state` parameter of a pending sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_state: Option<String>,
    /// Cached discovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery: Option<Value>,
}

fn registered_redirect_urls(client: Option<&Value>) -> Vec<String> {
    client
        .and_then(|c| c.get("redirect_uris"))
        .and_then(Value::as_array)
        .map(|uris| {
            uris.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// `mcp-auth.json`.
#[derive(Debug, Clone)]
pub struct CredentialStore {
    path: PathBuf,
}

static STORE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

impl CredentialStore {
    /// The store at `<agent dir>/mcp-auth.json`.
    pub fn new(agent_dir: &std::path::Path) -> Self {
        Self {
            path: agent_dir.join("mcp-auth.json"),
        }
    }

    fn keys(name: &str, server_url: &str) -> (String, String) {
        let legacy = normalize_url(server_url);
        (format!("{}|{legacy}", mcp_namespace(name)), legacy)
    }

    fn read(&self) -> BTreeMap<String, Value> {
        std::fs::read_to_string(&self.path)
            .ok()
            .filter(|text| !text.trim().is_empty())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn write(&self, states: &BTreeMap<String, Value>) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut text = serde_json::to_string_pretty(states).map_err(|e| e.to_string())?;
        text.push('\n');
        let tmp = self.path.with_extension("json.tmp");
        {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&tmp).map_err(|e| e.to_string())?;
            std::io::Write::write_all(&mut file, text.as_bytes()).map_err(|e| e.to_string())?;
        }
        std::fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }

    /// The server's view of the store.
    pub fn for_server(&self, name: &str, server_url: &str) -> ServerStore {
        ServerStore {
            store: self.clone(),
            name: name.to_string(),
            server_url: normalize_url(server_url),
        }
    }

    /// Stored tokens of a server (does not take over legacy state).
    pub fn tokens(&self, name: &str, server_url: &str) -> Option<OAuthTokens> {
        let (key, legacy) = Self::keys(name, server_url);
        let _guard = STORE_LOCK.lock();
        let states = self.read();
        states
            .get(&key)
            .or_else(|| states.get(&legacy))
            .and_then(|v| v.get("tokens").cloned())
            .and_then(|v| serde_json::from_value(v).ok())
    }

    /// Delete a server's credentials; returns whether any were stored.
    pub fn remove(&self, name: &str, server_url: &str) -> bool {
        let (key, legacy) = Self::keys(name, server_url);
        let _guard = STORE_LOCK.lock();
        let mut states = self.read();
        let removed = states.remove(&key).is_some() || states.remove(&legacy).is_some();
        if removed {
            let _ = self.write(&states);
        }
        removed
    }
}

/// One server's slice of the credential store.
#[derive(Debug, Clone)]
pub struct ServerStore {
    store: CredentialStore,
    name: String,
    server_url: String,
}

impl ServerStore {
    /// Load the server's state; a state of another URL counts as empty.
    pub fn load(&self) -> OAuthState {
        let (key, legacy) = CredentialStore::keys(&self.name, &self.server_url);
        let _guard = STORE_LOCK.lock();
        let mut states = self.store.read();
        if !states.contains_key(&key) {
            if let Some(value) = states.remove(&legacy) {
                states.insert(key.clone(), value);
                let _ = self.store.write(&states);
            }
        }
        states
            .get(&key)
            .cloned()
            .and_then(|v| serde_json::from_value::<OAuthState>(v).ok())
            .filter(|state| state.server_url == self.server_url)
            .unwrap_or_else(|| OAuthState {
                server_url: self.server_url.clone(),
                ..OAuthState::default()
            })
    }

    /// Replace the server's state.
    pub fn save(&self, state: &OAuthState) -> Result<(), String> {
        let (key, _) = CredentialStore::keys(&self.name, &self.server_url);
        let _guard = STORE_LOCK.lock();
        let mut states = self.store.read();
        let mut state = state.clone();
        state.server_url = self.server_url.clone();
        states.insert(
            key,
            serde_json::to_value(&state).map_err(|e| e.to_string())?,
        );
        self.store.write(&states)
    }

    fn update(&self, f: impl FnOnce(&mut OAuthState)) -> Result<(), String> {
        let mut state = self.load();
        f(&mut state);
        self.save(&state)
    }
}

// ---------------------------------------------------------------------------
// Settings and discovery
// ---------------------------------------------------------------------------

/// Resolved OAuth client settings of one server.
#[derive(Debug, Clone, Default)]
pub struct OAuthSettings {
    /// Pre-registered client id.
    pub client_id: Option<String>,
    /// Resolved client secret.
    pub client_secret: Option<String>,
    /// Fixed callback port.
    pub callback_port: Option<u16>,
    /// Loopback redirect URI.
    pub callback_url: Option<String>,
    /// Scopes to request.
    pub scope: Option<String>,
    /// `client_name` for registration.
    pub client_name: Option<String>,
    /// Use pi's Client ID Metadata Document.
    pub cimd: bool,
    /// Authorization server metadata URL.
    pub auth_server_metadata_url: Option<String>,
}

impl OAuthSettings {
    /// Resolve a config (the secret may reference `${VAR}` / `!cmd`).
    pub fn from_config(config: Option<&OAuthConfig>, server: &str) -> Result<Self, String> {
        let Some(config) = config else {
            return Ok(Self::default());
        };
        let client_secret = match &config.client_secret {
            Some(secret) => Some(super::resolve_config_value(
                secret,
                &format!("MCP server \"{server}\" oauth.clientSecret"),
            )?),
            None => None,
        };
        Ok(Self {
            client_id: config.client_id.clone(),
            client_secret,
            callback_port: config.callback_port,
            callback_url: config.callback_url.clone(),
            scope: config.scope.clone(),
            client_name: config.client_name.clone(),
            cimd: config.client_registration_cimd,
            auth_server_metadata_url: config.auth_server_metadata_url.clone(),
        })
    }
}

/// A `WWW-Authenticate` bearer challenge.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OAuthChallenge {
    /// `resource_metadata`.
    pub resource_metadata_url: Option<String>,
    /// `scope`.
    pub scope: Option<String>,
    /// `error`.
    pub error: Option<String>,
}

fn challenge_field(header: &str, name: &str) -> Option<String> {
    let lower = header.to_ascii_lowercase();
    let needle = format!("{name}=");
    let mut search = 0;
    while let Some(found) = lower[search..].find(&needle) {
        let start = search + found;
        let preceded = start == 0 || matches!(lower.as_bytes()[start - 1], b',' | b' ' | b'\t');
        let value_start = start + needle.len();
        search = value_start;
        if !preceded {
            continue;
        }
        let rest = &header[value_start..];
        let value = if let Some(quoted) = rest.strip_prefix('"') {
            quoted.split('"').next().unwrap_or_default().to_string()
        } else {
            rest.split([',', ' ', '\t'])
                .next()
                .unwrap_or_default()
                .to_string()
        };
        return (!value.is_empty()).then_some(value);
    }
    None
}

/// Parse a `WWW-Authenticate` header (`Bearer` / `DPoP` only).
pub fn parse_www_authenticate(header: Option<&str>) -> OAuthChallenge {
    let Some(header) = header else {
        return OAuthChallenge::default();
    };
    let scheme = header
        .trim_start()
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if scheme != "bearer" && scheme != "dpop" {
        return OAuthChallenge::default();
    }
    OAuthChallenge {
        resource_metadata_url: challenge_field(header, "resource_metadata")
            .filter(|u| url::Url::parse(u).is_ok()),
        scope: challenge_field(header, "scope"),
        error: challenge_field(header, "error"),
    }
}

/// OAuth protocol errors and everything else.
#[derive(Debug, Clone)]
enum FlowError {
    /// An OAuth error response (`invalid_grant`, …).
    Protocol { code: String, description: String },
    /// Everything else.
    Other(String),
}

impl std::fmt::Display for FlowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FlowError::Protocol { code, description } if code == description => {
                write!(f, "{code}")
            }
            FlowError::Protocol { code, description } => write!(f, "{code}: {description}"),
            FlowError::Other(message) => write!(f, "{message}"),
        }
    }
}

fn other(message: impl Into<String>) -> FlowError {
    FlowError::Other(message.into())
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(OAUTH_REQUEST_TIMEOUT)
        .build()
        .unwrap_or_default()
}

fn secure_endpoint(value: &str) -> Result<url::Url, FlowError> {
    let url = url::Url::parse(value).map_err(|e| other(format!("invalid URL {value}: {e}")))?;
    if url.scheme() != "https" && !is_loopback(url.host_str().unwrap_or_default()) {
        return Err(other(format!("OAuth endpoint {url} must use https")));
    }
    Ok(url)
}

fn trim_slash(path: &str) -> &str {
    path.strip_suffix('/').unwrap_or(path)
}

fn is_discovery_miss(status: u16) -> bool {
    (400..500).contains(&status) || status == 502
}

async fn fetch_metadata(
    client: &reqwest::Client,
    url: &str,
) -> Result<reqwest::Response, FlowError> {
    client
        .get(url)
        .header("accept", "application/json")
        .header("mcp-protocol-version", LATEST_PROTOCOL_VERSION)
        .send()
        .await
        .map_err(|e| other(format!("{url}: {e}")))
}

async fn discover_protected_resource(
    client: &reqwest::Client,
    server_url: &str,
    resource_metadata_url: Option<&str>,
) -> Result<Value, FlowError> {
    let server = url::Url::parse(server_url).map_err(|e| other(e.to_string()))?;
    let origin = server.origin().ascii_serialization();
    let first = match resource_metadata_url {
        Some(url) => url.to_string(),
        None => format!(
            "{origin}/.well-known/oauth-protected-resource{}",
            trim_slash(server.path())
        ),
    };
    let mut response = fetch_metadata(client, &first).await?;
    if resource_metadata_url.is_none()
        && server.path() != "/"
        && is_discovery_miss(response.status().as_u16())
    {
        response = fetch_metadata(
            client,
            &format!("{origin}/.well-known/oauth-protected-resource"),
        )
        .await?;
    }
    if !response.status().is_success() {
        return Err(other(format!(
            "HTTP {} loading OAuth protected resource metadata",
            response.status().as_u16()
        )));
    }
    let value: Value = response.json().await.map_err(|e| other(e.to_string()))?;
    if !value.get("resource").is_some_and(Value::is_string) {
        return Err(other("Invalid OAuth protected resource metadata"));
    }
    Ok(value)
}

fn validate_as_metadata(value: Value) -> Result<Value, FlowError> {
    let ok = ["issuer", "authorization_endpoint", "token_endpoint"]
        .iter()
        .all(|key| value.get(*key).is_some_and(Value::is_string));
    if !ok {
        return Err(other("Invalid OAuth authorization server metadata"));
    }
    Ok(value)
}

async fn discover_as_metadata(
    client: &reqwest::Client,
    authorization_server_url: &str,
) -> Result<Option<Value>, FlowError> {
    let issuer = url::Url::parse(authorization_server_url).map_err(|e| other(e.to_string()))?;
    let origin = issuer.origin().ascii_serialization();
    let path = trim_slash(issuer.path()).to_string();
    let mut urls = vec![
        format!("{origin}/.well-known/oauth-authorization-server{path}"),
        format!("{origin}/.well-known/openid-configuration{path}"),
    ];
    if !path.is_empty() {
        urls.push(format!("{origin}{path}/.well-known/openid-configuration"));
    }
    for url in urls {
        let response = fetch_metadata(client, &url).await?;
        let status = response.status().as_u16();
        if !response.status().is_success() {
            if is_discovery_miss(status) {
                continue;
            }
            return Err(other(format!(
                "HTTP {status} loading authorization server metadata from {url}"
            )));
        }
        let metadata =
            validate_as_metadata(response.json().await.map_err(|e| other(e.to_string()))?)?;
        let got = metadata["issuer"].as_str().unwrap_or_default();
        if trim_slash(got) != trim_slash(authorization_server_url) {
            return Err(other(format!(
                "OAuth issuer mismatch: expected {authorization_server_url}, got {got}"
            )));
        }
        return Ok(Some(metadata));
    }
    Ok(None)
}

struct Discovered {
    authorization_server_url: String,
    metadata: Option<Value>,
    resource_metadata: Option<Value>,
}

async fn discover_server_info(
    client: &reqwest::Client,
    server_url: &str,
    resource_metadata_url: Option<&str>,
    metadata_url: Option<&str>,
) -> Result<Discovered, FlowError> {
    let resource_metadata = discover_protected_resource(client, server_url, resource_metadata_url)
        .await
        .ok();
    if let Some(url) = metadata_url {
        let response = fetch_metadata(client, url).await?;
        if !response.status().is_success() {
            return Err(other(format!(
                "HTTP {} loading authorization server metadata from {url}",
                response.status().as_u16()
            )));
        }
        let metadata =
            validate_as_metadata(response.json().await.map_err(|e| other(e.to_string()))?)?;
        return Ok(Discovered {
            authorization_server_url: metadata["issuer"].as_str().unwrap_or_default().to_string(),
            metadata: Some(metadata),
            resource_metadata,
        });
    }
    let authorization_server_url = resource_metadata
        .as_ref()
        .and_then(|m| m.get("authorization_servers"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| {
            url::Url::parse(server_url)
                .and_then(|u| u.join("/"))
                .map(|u| u.to_string())
                .unwrap_or_else(|_| server_url.to_string())
        });
    let metadata = discover_as_metadata(client, &authorization_server_url).await?;
    Ok(Discovered {
        authorization_server_url,
        metadata,
        resource_metadata,
    })
}

fn select_resource(
    server_url: &str,
    metadata: Option<&Value>,
) -> Result<Option<String>, FlowError> {
    let Some(resource) = metadata
        .and_then(|m| m.get("resource"))
        .and_then(Value::as_str)
    else {
        return Ok(None);
    };
    let mismatch = || {
        other(format!(
            "Protected resource {resource} does not match MCP server {server_url}"
        ))
    };
    let mut requested = url::Url::parse(server_url).map_err(|_| mismatch())?;
    requested.set_fragment(None);
    let configured = url::Url::parse(resource).map_err(|_| mismatch())?;
    if requested.origin() != configured.origin() {
        return Err(mismatch());
    }
    let with_slash = |p: &str| {
        if p.ends_with('/') {
            p.to_string()
        } else {
            format!("{p}/")
        }
    };
    if !with_slash(requested.path()).starts_with(&with_slash(configured.path())) {
        return Err(mismatch());
    }
    Ok(Some(resource.to_string()))
}

/// Merge space-separated scope lists, each scope once.
fn merge_scopes(scopes: &[Option<&str>]) -> Option<String> {
    let mut merged: Vec<&str> = Vec::new();
    for scope in scopes.iter().flatten() {
        for item in scope.split_whitespace() {
            if !merged.contains(&item) {
                merged.push(item);
            }
        }
    }
    (!merged.is_empty()).then(|| merged.join(" "))
}

/// 12 characters identifying a server URL in callback paths.
fn callback_id(server_url: &str) -> String {
    let mut url = url::Url::parse(server_url)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| server_url.to_string());
    if let Some(index) = url.find('#') {
        url.truncate(index);
    }
    let digest = Sha256::digest(url.as_bytes());
    URL_SAFE_NO_PAD.encode(&digest[..9])
}

// ---------------------------------------------------------------------------
// The flow
// ---------------------------------------------------------------------------

enum FlowResult {
    Authorized,
    Redirect(String),
}

#[derive(Default)]
struct FlowOptions {
    authorization_code: Option<String>,
    iss: Option<String>,
    scope: Option<String>,
    resource_metadata_url: Option<String>,
    skip_refresh: bool,
}

struct Flow {
    server_url: String,
    store: ServerStore,
    settings: OAuthSettings,
    redirect_url: String,
    client: reqwest::Client,
}

impl Flow {
    fn client_metadata(&self) -> Value {
        let native = url::Url::parse(&self.redirect_url)
            .map(|u| {
                (u.scheme() != "http" && u.scheme() != "https")
                    || is_loopback(u.host_str().unwrap_or_default())
            })
            .unwrap_or(false);
        json!({
            "client_name": self.settings.client_name.clone().unwrap_or_else(|| "pi".to_string()),
            "redirect_uris": [self.redirect_url],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method":
                if self.settings.client_secret.is_some() { "client_secret_post" } else { "none" },
            "application_type": if native { "native" } else { "web" },
        })
    }

    fn configured_client(&self) -> Option<Value> {
        let id = self.settings.client_id.as_ref()?;
        let mut client = json!({ "client_id": id });
        if let Some(secret) = &self.settings.client_secret {
            client["client_secret"] = json!(secret);
        }
        Some(client)
    }

    /// pi's Client ID Metadata Document: `(client_id, redirect_uri)`.
    fn client_metadata_document(
        &self,
        metadata: Option<&Value>,
    ) -> Result<(String, String), FlowError> {
        let supports = metadata.is_some_and(|m| {
            m.get("client_id_metadata_document_supported") == Some(&Value::Bool(true))
                && m.get("token_endpoint_auth_methods_supported")
                    .and_then(Value::as_array)
                    .is_some_and(|a| a.iter().any(|v| v == "none"))
        });
        if !supports {
            return Err(other("The authorization server does not support Client ID Metadata Documents for public clients; remove oauth.clientRegistration \"cimd\""));
        }
        if metadata.and_then(|m| m.get("authorization_response_iss_parameter_supported"))
            == Some(&Value::Bool(true))
        {
            return Ok((
                format!("{CLIENT_METADATA_BASE_URL}/client.json"),
                self.redirect_url.clone(),
            ));
        }
        let id = callback_id(&self.server_url);
        let mut redirect = url::Url::parse(&self.redirect_url).map_err(|e| other(e.to_string()))?;
        redirect.set_path(&format!("{CALLBACK_PATH}/{id}"));
        Ok((
            format!("{CLIENT_METADATA_BASE_URL}/{id}/client.json"),
            redirect.to_string(),
        ))
    }

    async fn register_client(
        &self,
        as_url: &str,
        metadata: Option<&Value>,
        scope: Option<&str>,
    ) -> Result<Value, FlowError> {
        let endpoint = metadata
            .and_then(|m| m.get("registration_endpoint"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if metadata.is_some() && endpoint.is_none() {
            return Err(other(
                "Authorization server does not support dynamic client registration",
            ));
        }
        let endpoint = match endpoint {
            Some(endpoint) => endpoint,
            None => url::Url::parse(as_url)
                .and_then(|u| u.join("/register"))
                .map_err(|e| other(e.to_string()))?
                .to_string(),
        };
        let mut body = self.client_metadata();
        if let Some(scope) = scope {
            body["scope"] = json!(scope);
        }
        let response = self
            .client
            .post(&endpoint)
            .header("accept", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| other(format!("{endpoint}: {e}")))?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(other(format!(
                "Dynamic client registration failed with HTTP {}: {text}",
                status.as_u16()
            )));
        }
        let info: Value = response.json().await.map_err(|e| other(e.to_string()))?;
        if !info.get("client_id").is_some_and(Value::is_string) {
            return Err(other("Invalid client registration response"));
        }
        Ok(info)
    }

    async fn token_request(
        &self,
        as_url: &str,
        metadata: Option<&Value>,
        client_info: &Value,
        resource: Option<&str>,
        mut params: Vec<(String, String)>,
    ) -> Result<OAuthTokens, FlowError> {
        let endpoint = match metadata
            .and_then(|m| m.get("token_endpoint"))
            .and_then(Value::as_str)
        {
            Some(endpoint) => endpoint.to_string(),
            None => url::Url::parse(as_url)
                .and_then(|u| u.join("/token"))
                .map_err(|e| other(e.to_string()))?
                .to_string(),
        };
        let endpoint = secure_endpoint(&endpoint)?;
        if let Some(resource) = resource {
            params.push(("resource".to_string(), resource.to_string()));
        }
        let client_id = client_info["client_id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let secret = client_info
            .get("client_secret")
            .and_then(Value::as_str)
            .map(str::to_string);
        let supported: Vec<String> = metadata
            .and_then(|m| m.get("token_endpoint_auth_methods_supported"))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let hinted = client_info
            .get("token_endpoint_auth_method")
            .and_then(Value::as_str)
            .filter(|h| {
                ["client_secret_basic", "client_secret_post", "none"].contains(h)
                    && (supported.is_empty() || supported.iter().any(|s| s == h))
            });
        let method = match hinted {
            Some(h) => h.to_string(),
            None if supported.is_empty() => if secret.is_some() {
                "client_secret_basic"
            } else {
                "none"
            }
            .to_string(),
            None if secret.is_some() && supported.iter().any(|s| s == "client_secret_basic") => {
                "client_secret_basic".to_string()
            }
            None if secret.is_some() && supported.iter().any(|s| s == "client_secret_post") => {
                "client_secret_post".to_string()
            }
            None if supported.iter().any(|s| s == "none") => "none".to_string(),
            None => if secret.is_some() {
                "client_secret_post"
            } else {
                "none"
            }
            .to_string(),
        };
        let mut request = self
            .client
            .post(endpoint.clone())
            .header("accept", "application/json");
        if method == "client_secret_basic" {
            let secret = secret
                .clone()
                .ok_or_else(|| other("client_secret_basic requires a client secret"))?;
            request = request.header(
                "authorization",
                format!("Basic {}", STANDARD.encode(format!("{client_id}:{secret}"))),
            );
        } else {
            params.push(("client_id".to_string(), client_id));
            if method == "client_secret_post" {
                if let Some(secret) = secret {
                    params.push(("client_secret".to_string(), secret));
                }
            }
        }
        let response = request
            .form(&params)
            .send()
            .await
            .map_err(|e| other(format!("{endpoint}: {e}")))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        let value: Option<Value> = serde_json::from_str(&text).ok();
        if let Some(error) = value
            .as_ref()
            .and_then(|v| v.get("error"))
            .and_then(Value::as_str)
        {
            let description = value
                .as_ref()
                .and_then(|v| v.get("error_description"))
                .and_then(Value::as_str)
                .unwrap_or(error)
                .to_string();
            return Err(FlowError::Protocol {
                code: error.to_string(),
                description,
            });
        }
        if !status.is_success() {
            return Err(FlowError::Protocol {
                code: "server_error".to_string(),
                description: format!("HTTP {}: {text}", status.as_u16()),
            });
        }
        let value = value.ok_or_else(|| other("Invalid OAuth token response"))?;
        serde_json::from_value::<OAuthTokens>(value)
            .map_err(|_| other("Invalid OAuth token response"))
    }

    fn save_tokens(&self, tokens: OAuthTokens) -> Result<(), FlowError> {
        let expires = tokens.expires_in.map(|s| now_ms() + s * 1000.0);
        self.store
            .update(|state| {
                state.tokens = Some(tokens);
                state.tokens_expire_at = expires;
            })
            .map_err(other)
    }

    async fn run(&self, options: &FlowOptions) -> Result<FlowResult, FlowError> {
        let metadata_url = match &self.settings.auth_server_metadata_url {
            Some(url) => Some(secure_endpoint(url)?.to_string()),
            None => None,
        };
        let state = self.store.load();
        let cached = if metadata_url.is_none() {
            state.discovery.clone()
        } else {
            None
        };
        let cached_as = cached
            .as_ref()
            .and_then(|d| d.get("authorizationServerUrl"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let discovered = match cached_as {
            Some(as_url) => {
                let cached = cached.unwrap_or_default();
                let metadata = match cached.get("authorizationServerMetadata") {
                    Some(m) if m.is_object() => Some(m.clone()),
                    _ => discover_as_metadata(&self.client, &as_url).await?,
                };
                Discovered {
                    authorization_server_url: as_url,
                    metadata,
                    resource_metadata: cached
                        .get("resourceMetadata")
                        .cloned()
                        .filter(Value::is_object),
                }
            }
            None => {
                discover_server_info(
                    &self.client,
                    &self.server_url,
                    options.resource_metadata_url.as_deref(),
                    metadata_url.as_deref(),
                )
                .await?
            }
        };
        if metadata_url.is_none() {
            let mut discovery =
                json!({ "authorizationServerUrl": discovered.authorization_server_url });
            if let Some(m) = &discovered.metadata {
                discovery["authorizationServerMetadata"] = m.clone();
            }
            if let Some(m) = &discovered.resource_metadata {
                discovery["resourceMetadata"] = m.clone();
            }
            if let Some(url) = &options.resource_metadata_url {
                discovery["resourceMetadataUrl"] = json!(url);
            }
            self.store
                .update(|state| state.discovery = Some(discovery))
                .map_err(other)?;
        }
        let metadata = discovered.metadata.as_ref();
        let as_url = discovered.authorization_server_url.as_str();
        let resource = select_resource(&self.server_url, discovered.resource_metadata.as_ref())?;
        let supported_scopes = discovered
            .resource_metadata
            .as_ref()
            .and_then(|m| m.get("scopes_supported"))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .filter(|s| !s.is_empty());
        let scope = options
            .scope
            .clone()
            .filter(|s| !s.is_empty())
            .or(supported_scopes);
        let stored = self
            .configured_client()
            .or_else(|| self.store.load().client_information);
        let document = if stored.is_none() && self.settings.cimd {
            Some(self.client_metadata_document(metadata)?)
        } else {
            None
        };
        let client = match (stored, &document) {
            (Some(client), _) => client,
            (None, Some((client_id, _))) => json!({ "client_id": client_id }),
            (None, None) => {
                if options.authorization_code.is_some() {
                    return Err(other(
                        "OAuth client information is missing during code exchange",
                    ));
                }
                let client = self
                    .register_client(as_url, metadata, scope.as_deref())
                    .await?;
                if self.settings.client_id.is_none() {
                    let saved = client.clone();
                    self.store
                        .update(|state| state.client_information = Some(saved))
                        .map_err(other)?;
                }
                client
            }
        };
        let redirect_url = document
            .as_ref()
            .map(|(_, redirect)| redirect.clone())
            .unwrap_or_else(|| self.redirect_url.clone());

        if let Some(code) = &options.authorization_code {
            let issuer = metadata
                .and_then(|m| m.get("issuer"))
                .and_then(Value::as_str);
            let iss_supported = metadata
                .and_then(|m| m.get("authorization_response_iss_parameter_supported"))
                == Some(&Value::Bool(true));
            if (options.iss.is_some() || iss_supported) && options.iss.as_deref() != issuer {
                return Err(other(format!(
                    "OAuth issuer mismatch: expected {}, got {}",
                    issuer.unwrap_or("none"),
                    options.iss.as_deref().unwrap_or("none")
                )));
            }
            let verifier = self
                .store
                .load()
                .code_verifier
                .ok_or_else(|| other("No OAuth PKCE code verifier is stored"))?;
            let mut tokens = self
                .token_request(
                    as_url,
                    metadata,
                    &client,
                    resource.as_deref(),
                    vec![
                        ("grant_type".into(), "authorization_code".into()),
                        ("code".into(), code.clone()),
                        ("code_verifier".into(), verifier),
                        ("redirect_uri".into(), redirect_url.clone()),
                    ],
                )
                .await?;
            if tokens.scope.is_none() {
                tokens.scope = scope.clone();
            }
            self.save_tokens(tokens)?;
            return Ok(FlowResult::Authorized);
        }

        let existing = if options.skip_refresh {
            None
        } else {
            self.store.load().tokens
        };
        if let Some(refresh_token) = existing.as_ref().and_then(|t| t.refresh_token.clone()) {
            let result = self
                .token_request(
                    as_url,
                    metadata,
                    &client,
                    resource.as_deref(),
                    vec![
                        ("grant_type".into(), "refresh_token".into()),
                        ("refresh_token".into(), refresh_token.clone()),
                    ],
                )
                .await;
            match result {
                Ok(mut tokens) => {
                    if tokens.refresh_token.is_none() {
                        tokens.refresh_token = Some(refresh_token);
                    }
                    if tokens.scope.is_none() {
                        tokens.scope = existing.as_ref().and_then(|t| t.scope.clone());
                    }
                    self.save_tokens(tokens)?;
                    return Ok(FlowResult::Authorized);
                }
                Err(FlowError::Protocol { code, description }) if code != "server_error" => {
                    return Err(FlowError::Protocol { code, description });
                }
                Err(_) => {}
            }
        }

        if let Some(response_types) = metadata
            .and_then(|m| m.get("response_types_supported"))
            .and_then(Value::as_array)
        {
            if !response_types.iter().any(|t| t == "code") {
                return Err(other(
                    "Authorization server does not support authorization codes",
                ));
            }
        }
        if let Some(methods) = metadata
            .and_then(|m| m.get("code_challenge_methods_supported"))
            .and_then(Value::as_array)
        {
            if !methods.iter().any(|m| m == "S256") {
                return Err(other("Authorization server does not support PKCE S256"));
            }
        }
        let oauth_state = match self.store.load().oauth_state {
            Some(state) => state,
            None => {
                let mut bytes = [0u8; 32];
                getrandom::getrandom(&mut bytes).map_err(|e| other(e.to_string()))?;
                let state: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
                let saved = state.clone();
                self.store
                    .update(|s| s.oauth_state = Some(saved))
                    .map_err(other)?;
                state
            }
        };
        let endpoint = match metadata
            .and_then(|m| m.get("authorization_endpoint"))
            .and_then(Value::as_str)
        {
            Some(e) => e.to_string(),
            None => url::Url::parse(as_url)
                .and_then(|u| u.join("/authorize"))
                .map_err(|e| other(e.to_string()))?
                .to_string(),
        };
        let mut url = url::Url::parse(&endpoint).map_err(|e| other(e.to_string()))?;
        let pkce = pi_ai::auth::oauth::generate_pkce();
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("response_type", "code")
                .append_pair(
                    "client_id",
                    client["client_id"].as_str().unwrap_or_default(),
                )
                .append_pair("code_challenge", &pkce.challenge)
                .append_pair("code_challenge_method", "S256")
                .append_pair("redirect_uri", &redirect_url)
                .append_pair("state", &oauth_state);
            if let Some(scope) = &scope {
                query.append_pair("scope", scope);
                if scope.split_whitespace().any(|s| s == "offline_access") {
                    query.append_pair("prompt", "consent");
                }
            }
            if let Some(resource) = &resource {
                query.append_pair("resource", resource);
            }
        }
        let verifier = pkce.verifier.clone();
        self.store
            .update(|s| s.code_verifier = Some(verifier))
            .map_err(other)?;
        Ok(FlowResult::Redirect(url.to_string()))
    }

    /// `authorizeMcp`: one retry after invalid client / grant errors.
    async fn authorize(&self, options: &FlowOptions) -> Result<FlowResult, FlowError> {
        match self.run(options).await {
            Err(FlowError::Protocol { code, .. })
                if code == "invalid_client" || code == "unauthorized_client" =>
            {
                self.store
                    .update(|s| *s = OAuthState::default())
                    .map_err(other)?;
                self.run(options).await
            }
            Err(FlowError::Protocol { code, .. }) if code == "invalid_grant" => {
                self.store
                    .update(|s| {
                        s.tokens = None;
                        s.tokens_expire_at = None;
                    })
                    .map_err(other)?;
                self.run(options).await
            }
            other => other,
        }
    }
}

/// Where the loopback callback server listens.
struct CallbackSettings {
    host: String,
    redirect_host: String,
    port: Option<u16>,
    path: String,
    fixed_redirect_url: Option<String>,
}

fn callback_settings(settings: &OAuthSettings) -> CallbackSettings {
    let configured = settings.callback_url.clone();
    let mut url = configured
        .as_deref()
        .and_then(|u| url::Url::parse(u).ok())
        .unwrap_or_else(|| {
            url::Url::parse(&format!("http://{CALLBACK_HOST}{CALLBACK_PATH}")).expect("valid URL")
        });
    let address = url
        .host_str()
        .unwrap_or(CALLBACK_HOST)
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let port = url.port().or(settings.callback_port);
    let fixed_redirect_url = if url.port().is_some() {
        configured
    } else if let Some(port) = port {
        let _ = url.set_port(Some(port));
        Some(url.to_string())
    } else {
        None
    };
    CallbackSettings {
        host: if address == "localhost" {
            CALLBACK_HOST.to_string()
        } else {
            address.clone()
        },
        redirect_host: address,
        port,
        path: url.path().to_string(),
        fixed_redirect_url,
    }
}

// ---------------------------------------------------------------------------
// Auth providers for connections
// ---------------------------------------------------------------------------

/// Bearer tokens from the credential store, refreshed when about to expire
/// or after a 401.
pub struct OAuthAuthProvider {
    server_url: String,
    store: ServerStore,
    settings: Arc<dyn Fn() -> Result<OAuthSettings, String> + Send + Sync>,
    challenge: Arc<parking_lot::Mutex<Option<OAuthChallenge>>>,
    refreshing: tokio::sync::Mutex<()>,
}

impl OAuthAuthProvider {
    /// Provider for one server. `challenge` receives the server's last
    /// `WWW-Authenticate` challenge, which sign-in uses.
    pub fn new(
        server_url: &str,
        store: ServerStore,
        settings: Arc<dyn Fn() -> Result<OAuthSettings, String> + Send + Sync>,
        challenge: Arc<parking_lot::Mutex<Option<OAuthChallenge>>>,
    ) -> Self {
        Self {
            server_url: server_url.to_string(),
            store,
            settings,
            challenge,
            refreshing: tokio::sync::Mutex::new(()),
        }
    }

    async fn refresh(
        &self,
        stale: Option<&str>,
        challenge: Option<&OAuthChallenge>,
    ) -> Result<(), McpError> {
        let _guard = self.refreshing.lock().await;
        let state = self.store.load();
        if state.tokens.as_ref().map(|t| t.access_token.as_str()) != stale {
            return Ok(());
        }
        if state
            .tokens
            .as_ref()
            .and_then(|t| t.refresh_token.as_ref())
            .is_none()
        {
            return Err(McpError::SignInRequired);
        }
        let settings = (self.settings)().map_err(McpError::Other)?;
        let redirect_url = callback_settings(&settings)
            .fixed_redirect_url
            .or_else(|| {
                registered_redirect_urls(state.client_information.as_ref())
                    .into_iter()
                    .next()
            })
            .unwrap_or_else(|| FALLBACK_REDIRECT_URL.to_string());
        let flow = Flow {
            server_url: self.server_url.clone(),
            store: self.store.clone(),
            settings,
            redirect_url,
            client: http_client(),
        };
        let options = FlowOptions {
            resource_metadata_url: challenge.and_then(|c| c.resource_metadata_url.clone()),
            scope: challenge.and_then(|c| c.scope.clone()),
            ..FlowOptions::default()
        };
        match flow.authorize(&options).await {
            Ok(FlowResult::Authorized) => Ok(()),
            Ok(FlowResult::Redirect(_)) => Err(McpError::SignInRequired),
            Err(err) => Err(McpError::Other(format!("OAuth refresh failed: {err}"))),
        }
    }
}

#[async_trait]
impl AuthProvider for OAuthAuthProvider {
    async fn token(&self) -> Option<String> {
        drop(self.refreshing.lock().await);
        let state = self.store.load();
        let token = state.tokens.as_ref().map(|t| t.access_token.clone());
        let expired = state
            .tokens_expire_at
            .is_some_and(|at| at - REFRESH_SKEW_MS <= now_ms());
        let refreshable = state
            .tokens
            .as_ref()
            .is_some_and(|t| t.refresh_token.is_some());
        if !expired || !refreshable {
            return token;
        }
        // Failures fall through: the request goes out with the old token
        // and a 401 decides what happens.
        let _ = self.refresh(token.as_deref(), None).await;
        self.store.load().tokens.map(|t| t.access_token)
    }

    async fn on_unauthorized(
        &self,
        www_authenticate: Option<&str>,
        token: Option<&str>,
    ) -> Result<(), McpError> {
        let challenge = parse_www_authenticate(www_authenticate);
        *self.challenge.lock() = Some(challenge.clone());
        if challenge.error.as_deref() == Some("insufficient_scope") {
            return Err(McpError::SignInRequired);
        }
        self.refresh(token, Some(&challenge)).await
    }
}

/// Bearer tokens of a pi provider (`auth.provider`), read on every request.
pub struct ProviderTokenAuth {
    /// Resolves the provider's current token.
    pub token: Arc<
        dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>>
            + Send
            + Sync,
    >,
}

#[async_trait]
impl AuthProvider for ProviderTokenAuth {
    async fn token(&self) -> Option<String> {
        (self.token)().await
    }

    async fn on_unauthorized(
        &self,
        www_authenticate: Option<&str>,
        _token: Option<&str>,
    ) -> Result<(), McpError> {
        Err(McpError::AuthRequired {
            www_authenticate: www_authenticate.map(str::to_string),
        })
    }
}

// ---------------------------------------------------------------------------
// Sign-in
// ---------------------------------------------------------------------------

/// A sign-in waiting for the browser.
pub struct PendingSignIn {
    /// The URL to open.
    pub authorization_url: String,
    flow: Flow,
    state: String,
    redirect_path: String,
    redirect_url: String,
    scope: Option<String>,
    resource_metadata_url: Option<String>,
    callback: CallbackServer,
}

/// Outcome of [`begin_sign_in`].
pub enum SignIn {
    /// The stored refresh token was enough.
    Authorized,
    /// The user has to approve access in the browser.
    Pending(Box<PendingSignIn>),
}

/// Start signing in to a server: refresh when possible, otherwise prepare
/// the browser flow and listen for its callback.
pub async fn begin_sign_in(
    server_url: &str,
    store: ServerStore,
    settings: OAuthSettings,
    challenge: Option<OAuthChallenge>,
) -> Result<SignIn, String> {
    let stored = store.load();
    let step_up = challenge.as_ref().and_then(|c| c.error.as_deref()) == Some("insufficient_scope");
    let callback_options = callback_settings(&settings);
    let registered = registered_redirect_urls(stored.client_information.as_ref())
        .into_iter()
        .next();
    let preferred_port = callback_options.port.or_else(|| {
        registered
            .as_deref()
            .and_then(|u| url::Url::parse(u).ok())
            .and_then(|u| u.port())
    });
    let mut extra_paths = Vec::new();
    if settings.cimd {
        extra_paths.push(format!("{CALLBACK_PATH}/{}", callback_id(server_url)));
    }
    let callback = CallbackServer::listen(
        &callback_options,
        extra_paths,
        preferred_port,
        callback_options.port.is_some(),
    )
    .await?;
    let redirect_url = callback_options
        .fixed_redirect_url
        .clone()
        .unwrap_or_else(|| callback.redirect_url.clone());

    let mut next = stored.clone();
    next.oauth_state = None;
    let keep_client = settings.client_id.is_some()
        || if settings.cimd {
            stored.client_information.is_none()
        } else {
            registered_redirect_urls(stored.client_information.as_ref()).contains(&redirect_url)
        };
    if !keep_client {
        next.client_information = None;
        next.tokens = None;
        next.tokens_expire_at = None;
    }
    store.save(&next)?;

    // A server asking for more scope gets it on top of the configured scope
    // and, since the challenge may list only the missing scopes, on top of
    // the scope granted so far.
    let challenged = challenge.as_ref().and_then(|c| c.scope.clone());
    let challenged = match (step_up, challenged) {
        (true, Some(challenged)) => merge_scopes(&[
            stored.tokens.as_ref().and_then(|t| t.scope.as_deref()),
            Some(challenged.as_str()),
        ]),
        (_, challenged) => challenged,
    };
    let scope = merge_scopes(&[settings.scope.as_deref(), challenged.as_deref()]);
    let resource_metadata_url = challenge
        .as_ref()
        .and_then(|c| c.resource_metadata_url.clone());
    let flow = Flow {
        server_url: server_url.to_string(),
        store: store.clone(),
        settings,
        redirect_url: redirect_url.clone(),
        client: http_client(),
    };
    let options = FlowOptions {
        scope: scope.clone(),
        resource_metadata_url: resource_metadata_url.clone(),
        skip_refresh: step_up,
        ..FlowOptions::default()
    };
    let authorization_url = match flow.authorize(&options).await.map_err(|e| e.to_string())? {
        FlowResult::Authorized => return Ok(SignIn::Authorized),
        FlowResult::Redirect(url) => url,
    };
    let state = store
        .load()
        .oauth_state
        .ok_or_else(|| "OAuth flow did not record a state".to_string())?;
    let redirect_target = url::Url::parse(&authorization_url)
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "redirect_uri")
                .map(|(_, v)| v.into_owned())
        })
        .unwrap_or_else(|| redirect_url.clone());
    let redirect_path = url::Url::parse(&redirect_target)
        .map(|u| u.path().to_string())
        .unwrap_or_else(|_| CALLBACK_PATH.to_string());
    Ok(SignIn::Pending(Box::new(PendingSignIn {
        authorization_url,
        flow,
        state,
        redirect_path,
        redirect_url: redirect_target,
        scope,
        resource_metadata_url,
        callback,
    })))
}

impl PendingSignIn {
    /// Wait for the browser callback (or a pasted redirect URL on
    /// `manual`), then exchange the code. `cancel` stops the wait.
    pub async fn finish(
        self,
        manual: Option<tokio::sync::mpsc::UnboundedReceiver<String>>,
        cancel: CancellationToken,
    ) -> Result<(), String> {
        let PendingSignIn {
            flow,
            state,
            redirect_path,
            redirect_url,
            scope,
            resource_metadata_url,
            callback,
            ..
        } = self;
        let from_browser = callback.wait(state.clone(), redirect_path);
        let from_user = async {
            let Some(mut manual) = manual else {
                return std::future::pending::<Result<(String, Option<String>), String>>().await;
            };
            loop {
                let Some(input) = manual.recv().await else {
                    return std::future::pending().await;
                };
                if input.trim().is_empty() {
                    return Err("Sign-in cancelled".to_string());
                }
                return response_from_redirect_url(&input, &state, &redirect_url);
            }
        };
        let (code, iss) = tokio::select! {
            result = from_browser => result?,
            result = from_user => result?,
            _ = cancel.cancelled() => return Err("Sign-in cancelled".to_string()),
        };
        let options = FlowOptions {
            authorization_code: Some(code),
            iss,
            scope,
            resource_metadata_url,
            ..FlowOptions::default()
        };
        match flow.authorize(&options).await {
            Ok(_) => Ok(()),
            Err(err) => Err(err.to_string()),
        }
    }
}

fn response_from_redirect_url(
    input: &str,
    state: &str,
    redirect_url: &str,
) -> Result<(String, Option<String>), String> {
    let url = url::Url::parse(input.trim())
        .map_err(|_| "Expected the full redirect URL from the browser address bar".to_string())?;
    let expected = url::Url::parse(redirect_url).map_err(|e| e.to_string())?;
    if url.origin() != expected.origin() || url.path() != expected.path() {
        return Err("The redirect URL does not match this sign-in's redirect URI".to_string());
    }
    let param = |name: &str| {
        url.query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    };
    if let Some(error) = param("error") {
        return Err(param("error_description").unwrap_or(error));
    }
    if param("state").as_deref() != Some(state) {
        return Err("The redirect URL belongs to a different sign-in".to_string());
    }
    let code = param("code")
        .ok_or_else(|| "The redirect URL does not contain an authorization code".to_string())?;
    Ok((code, param("iss")))
}

/// Minimal loopback server for the OAuth redirect.
struct CallbackServer {
    listener: TcpListener,
    redirect_url: String,
    paths: Vec<String>,
}

impl CallbackServer {
    async fn listen(
        settings: &CallbackSettings,
        extra_paths: Vec<String>,
        port: Option<u16>,
        required: bool,
    ) -> Result<Self, String> {
        let bind = |port: u16| TcpListener::bind((settings.host.clone(), port));
        let listener = match bind(port.unwrap_or(0)).await {
            Ok(listener) => listener,
            Err(err) if required || port.is_none() => {
                return Err(format!(
                    "could not listen for the OAuth callback on {}:{}: {err}",
                    settings.host,
                    port.unwrap_or(0)
                ))
            }
            Err(_) => bind(0).await.map_err(|e| e.to_string())?,
        };
        let bound = listener.local_addr().map_err(|e| e.to_string())?.port();
        let host = if settings.redirect_host.contains(':') {
            format!("[{}]", settings.redirect_host)
        } else {
            settings.redirect_host.clone()
        };
        let mut paths = vec![settings.path.clone()];
        paths.extend(extra_paths);
        Ok(Self {
            listener,
            redirect_url: format!("http://{host}:{bound}{}", settings.path),
            paths,
        })
    }

    async fn wait(self, state: String, path: String) -> Result<(String, Option<String>), String> {
        loop {
            let (mut stream, _) = self.listener.accept().await.map_err(|e| e.to_string())?;
            let mut buf = vec![0u8; 16 * 1024];
            let mut read = 0;
            let ok = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let n = stream.read(&mut buf[read..]).await.ok()?;
                    if n == 0 {
                        return Some(());
                    }
                    read += n;
                    if buf[..read].windows(4).any(|w| w == b"\r\n\r\n") || read == buf.len() {
                        return Some(());
                    }
                }
            })
            .await;
            if !matches!(ok, Ok(Some(()))) {
                continue;
            }
            let request = String::from_utf8_lossy(&buf[..read]).to_string();
            let target = request
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_string();
            let url = url::Url::parse(&format!("http://localhost{target}")).ok();
            let Some(url) = url else {
                respond(&mut stream, 400, "Bad request").await;
                continue;
            };
            if url.path() != path && !self.paths.iter().any(|p| p == url.path()) {
                respond(&mut stream, 404, "Not found").await;
                continue;
            }
            let param = |name: &str| {
                url.query_pairs()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.into_owned())
            };
            if let Some(error) = param("error") {
                let detail = param("error_description").unwrap_or_else(|| error.clone());
                let page = pi_ai::auth::oauth::oauth_error_html(
                    "Sign-in to the MCP server failed.",
                    Some(&detail),
                );
                respond_html(&mut stream, 400, &page).await;
                return Err(detail);
            }
            if param("state").as_deref() != Some(state.as_str()) {
                let page =
                    pi_ai::auth::oauth::oauth_error_html("The sign-in state does not match.", None);
                respond_html(&mut stream, 400, &page).await;
                continue;
            }
            let Some(code) = param("code") else {
                let page = pi_ai::auth::oauth::oauth_error_html(
                    "No authorization code was returned.",
                    None,
                );
                respond_html(&mut stream, 400, &page).await;
                continue;
            };
            let page = pi_ai::auth::oauth::oauth_success_html(
                "Signed in to the MCP server. You may now close this page.",
            );
            respond_html(&mut stream, 200, &page).await;
            return Ok((code, param("iss")));
        }
    }
}

async fn respond(stream: &mut tokio::net::TcpStream, status: u16, text: &str) {
    let body = text.as_bytes();
    let head = format!(
        "HTTP/1.1 {status} {text}\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body).await;
}

async fn respond_html(stream: &mut tokio::net::TcpStream, status: u16, html: &str) {
    let reason = if status == 200 { "OK" } else { "Bad Request" };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        html.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(html.as_bytes()).await;
    let _ = stream.flush().await;
}

/// Open a URL in the platform browser; failures are ignored (the URL is
/// also printed).
pub fn open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let result = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let result = std::process::Command::new("xdg-open")
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let _ = result;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bearer_challenges() {
        let challenge = parse_www_authenticate(Some(
            "Bearer resource_metadata=\"https://a.dev/.well-known/oauth-protected-resource\", scope=\"x y\", error=insufficient_scope",
        ));
        assert_eq!(challenge.scope.as_deref(), Some("x y"));
        assert_eq!(challenge.error.as_deref(), Some("insufficient_scope"));
        assert!(challenge.resource_metadata_url.is_some());
        assert_eq!(
            parse_www_authenticate(Some("Basic realm=x")),
            OAuthChallenge::default()
        );
    }

    #[test]
    fn callback_id_is_twelve_chars() {
        assert_eq!(callback_id("https://mcp.example.com/mcp").len(), 12);
    }

    #[test]
    fn redirect_url_parsing() {
        let parsed = response_from_redirect_url(
            "http://127.0.0.1:5000/callback?code=abc&state=s1",
            "s1",
            "http://127.0.0.1:5000/callback",
        )
        .unwrap();
        assert_eq!(parsed.0, "abc");
        assert!(response_from_redirect_url(
            "http://127.0.0.1:5000/callback?code=abc&state=s2",
            "s1",
            "http://127.0.0.1:5000/callback",
        )
        .is_err());
    }
}
