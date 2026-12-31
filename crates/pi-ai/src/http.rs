//! The HTTP client every provider adapter and OAuth flow builds from.
//!
//! Upstream funnels all provider traffic through one undici dispatcher and
//! folds the `httpProxy` setting into it (`core/http-dispatcher.ts:45-50`):
//! the setting is written into `HTTP_PROXY` / `HTTPS_PROXY` *only when those
//! are unset* (`??=`), and the dispatcher then reads the environment. The
//! environment therefore wins over the setting.
//!
//! `reqwest` is a workspace dependency of this crate with
//! `default-features = false`, so it does **not** pick up a proxy from the
//! environment by itself. Every adapter that builds a client has to come
//! through here or the user's `httpProxy` is silently ignored.

use std::sync::OnceLock;
use std::time::Duration;

/// Ceiling on DNS + TCP + TLS handshake, before any request bytes are sent.
///
/// `reqwest` applies `timeout()` to the *whole* exchange including a streamed
/// body, so it cannot be used here: a long generation is a healthy response,
/// and a blanket deadline would truncate it. What has no healthy reason to
/// take minutes is establishing the connection, so this bounds only that, and
/// a provider that accepts the socket and then stalls on the handshake fails
/// as a retryable transport error instead of pinning the turn forever.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// The `httpProxy` setting, recorded once at startup.
static SETTINGS_PROXY: OnceLock<Option<String>> = OnceLock::new();
/// The `httpIdleTimeoutMs` setting (0 disables), recorded once at startup.
static IDLE_TIMEOUT_MS: OnceLock<u64> = OnceLock::new();
/// The shared client, built on first use.
static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

/// Record the `httpProxy` setting.
///
/// Call this once, before any request goes out; a second call is ignored (and
/// the client, once built, keeps the proxy it was built with). Upstream applies
/// the setting at the same point in startup (`main.ts:583`, `main.ts:850`).
pub fn set_settings_proxy(proxy: Option<String>) {
    let _ = SETTINGS_PROXY.set(proxy);
}

/// Record the `httpIdleTimeoutMs` setting: the longest the response may stay
/// silent (headers or between body chunks) before the request fails. `0`
/// disables it. Same call-once-before-first-request rule as
/// [`set_settings_proxy`].
pub fn set_idle_timeout_ms(timeout_ms: u64) {
    let _ = IDLE_TIMEOUT_MS.set(timeout_ms);
}

/// The proxy URL in effect for a request.
///
/// The environment wins, mirroring upstream's `process.env.HTTP_PROXY ??= proxy`:
/// a proxy the user exported for the whole shell is not overridden by a value
/// in `settings.json`. `HTTPS_PROXY` outranks `HTTP_PROXY`, because the
/// providers all speak TLS; the lower-case spellings are honoured because the
/// shell does not care which you type.
fn resolve_proxy(settings: Option<&str>, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let cleaned = |value: String| {
        let trimmed = value.trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    };
    ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"]
        .into_iter()
        .find_map(env)
        .and_then(cleaned)
        .or_else(|| settings.map(str::to_string).and_then(cleaned))
}

/// The proxy in effect right now, reading the real environment.
fn effective_proxy() -> Option<String> {
    let settings = SETTINGS_PROXY.get().and_then(|value| value.as_deref());
    resolve_proxy(settings, &|key| std::env::var(key).ok())
}

/// Whether an HTTP proxy is in effect (environment or `httpProxy` setting).
pub fn proxy_configured() -> bool {
    effective_proxy().is_some()
}

/// A client builder with the proxy and the connect timeout applied.
///
/// Use this when the caller needs to set something extra (the OAuth flows add
/// a user agent); everyone else calls [`client`].
pub fn builder() -> reqwest::ClientBuilder {
    let mut builder = reqwest::Client::builder().connect_timeout(CONNECT_TIMEOUT);
    if let Some(ms) = IDLE_TIMEOUT_MS.get().copied().filter(|ms| *ms > 0) {
        builder = builder.read_timeout(Duration::from_millis(ms));
    }
    if let Some(url) = effective_proxy() {
        match reqwest::Proxy::all(&url) {
            // `NO_PROXY` / `no_proxy` hosts bypass the proxy, as in undici's
            // env-proxy dispatcher.
            Ok(proxy) => builder = builder.proxy(proxy.no_proxy(reqwest::NoProxy::from_env())),
            // A malformed proxy must not sink every request: the run
            // continues unproxied, which is what an absent value would do.
            Err(err) => {
                eprintln!("pi: ignoring unusable httpProxy `{url}`: {err}");
            }
        }
    }
    builder
}

/// The shared client. `reqwest::Client` is an `Arc` internally, so the clone
/// is cheap and the connection pool stays shared.
pub fn client() -> reqwest::Client {
    CLIENT.get_or_init(build).clone()
}

fn build() -> reqwest::Client {
    builder().build().unwrap_or_else(|_| reqwest::Client::new())
}

/// The session id every provider request carries, set once at startup.
///
/// A `RwLock` rather than a `OnceLock` because the id is resolved more than
/// once during startup (the binary picks one, then print mode — which resolves
/// its own — may replace it). Whichever value is in place when the first
/// request goes out is the one that is used; a process serves one session.
static SESSION_ID: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

/// Record the session id provider requests should identify themselves with.
pub fn set_session_id(id: impl Into<String>) {
    match SESSION_ID.write() {
        Ok(mut guard) => *guard = Some(id.into()),
        // A poisoned lock still holds a usable `Option`; taking it back is
        // better than dropping the id entirely.
        Err(poisoned) => *poisoned.into_inner() = Some(id.into()),
    }
}

const OPENROUTER_HOST: &str = "openrouter.ai";
const NVIDIA_NIM_HOST: &str = "integrate.api.nvidia.com";
const CLOUDFLARE_API_HOST: &str = "api.cloudflare.com";
const CLOUDFLARE_AI_GATEWAY_HOST: &str = "gateway.ai.cloudflare.com";
/// The host whose gateway routes by session. The gateway answers
/// `400 MissingSessionID` without the session headers, so a model behind
/// this host cannot stream at all until they are on the request.
const OPENCODE_HOST: &str = "opencode.ai";

/// The `enableInstallTelemetry` setting, recorded at startup. `None` means the
/// host never recorded it, which reads as upstream's default (enabled).
static INSTALL_TELEMETRY: std::sync::RwLock<Option<bool>> = std::sync::RwLock::new(None);

/// Record the `enableInstallTelemetry` setting. `PI_TELEMETRY` still wins
/// over it, as in upstream `isInstallTelemetryEnabled`.
pub fn set_install_telemetry_enabled(enabled: bool) {
    match INSTALL_TELEMETRY.write() {
        Ok(mut guard) => *guard = Some(enabled),
        Err(poisoned) => *poisoned.into_inner() = Some(enabled),
    }
}

/// Upstream `isInstallTelemetryEnabled`: `PI_TELEMETRY` (`1` / `true` / `yes`,
/// any case) when set, else the recorded setting, else enabled.
pub fn install_telemetry_enabled() -> bool {
    let setting = match INSTALL_TELEMETRY.read() {
        Ok(guard) => *guard,
        Err(poisoned) => *poisoned.into_inner(),
    };
    resolve_install_telemetry(std::env::var("PI_TELEMETRY").ok().as_deref(), setting)
}

fn resolve_install_telemetry(env: Option<&str>, setting: Option<bool>) -> bool {
    match env {
        Some(value) => matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
        None => setting.unwrap_or(true),
    }
}

/// The headers upstream's `getSessionHeaders` adds: the opencode session
/// routing pair, for the `opencode` / `opencode-go` providers and any model
/// whose `baseUrl` host is `opencode.ai`.
fn session_headers(
    provider: &str,
    base_url: &str,
    session_id: Option<&str>,
) -> Vec<(&'static str, String)> {
    let Some(session_id) = session_id.filter(|id| !id.is_empty()) else {
        return Vec::new();
    };
    if provider != "opencode" && provider != "opencode-go" && !host_is(base_url, OPENCODE_HOST) {
        return Vec::new();
    }
    vec![
        ("x-opencode-session", session_id.to_string()),
        ("x-opencode-client", "pi".to_string()),
    ]
}

/// The headers upstream's `getDefaultAttributionHeaders` adds for
/// OpenRouter, NVIDIA NIM and Cloudflare; empty when install telemetry is off.
fn default_attribution_headers(
    provider: &str,
    base_url: &str,
    telemetry_enabled: bool,
) -> Vec<(&'static str, String)> {
    if !telemetry_enabled {
        return Vec::new();
    }
    let pairs: &[(&'static str, &str)] =
        if provider == "openrouter" || base_url.contains(OPENROUTER_HOST) {
            &[
                ("HTTP-Referer", "https://pi.dev"),
                ("X-OpenRouter-Title", "pi"),
                ("X-OpenRouter-Categories", "cli-agent"),
            ]
        } else if provider == "nvidia" || host_is(base_url, NVIDIA_NIM_HOST) {
            &[("X-BILLING-INVOKE-ORIGIN", "Pi")]
        } else if provider == "cloudflare-workers-ai"
            || provider == "cloudflare-ai-gateway"
            || host_is(base_url, CLOUDFLARE_API_HOST)
            || host_is(base_url, CLOUDFLARE_AI_GATEWAY_HOST)
        {
            &[("User-Agent", "pi-coding-agent")]
        } else {
            &[]
        };
    pairs
        .iter()
        .map(|(name, value)| (*name, (*value).to_string()))
        .collect()
}

/// Everything upstream's `mergeProviderAttributionHeaders` adds before the
/// caller's own headers: session headers, then the default attribution
/// headers (`core/provider-attribution.ts`).
pub fn provider_attribution_headers(
    provider: &str,
    base_url: &str,
    session_id: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut headers = session_headers(provider, base_url, session_id);
    headers.extend(default_attribution_headers(
        provider,
        base_url,
        install_telemetry_enabled(),
    ));
    headers
}

/// Set (not append) `headers` on `request`, replacing any same-named header
/// the adapter already added.
fn set_headers(
    request: reqwest::RequestBuilder,
    headers: &[(&'static str, String)],
) -> reqwest::RequestBuilder {
    if headers.is_empty() {
        return request;
    }
    let (client, built) = request.build_split();
    let Ok(mut built) = built else {
        return client.get("");
    };
    let map = built.headers_mut();
    for (name, value) in headers {
        let Ok(name) = reqwest::header::HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        if let Ok(value) = reqwest::header::HeaderValue::from_str(value) {
            map.insert(name, value);
        }
    }
    reqwest::RequestBuilder::from_parts(client, built)
}

/// Add the provider attribution headers for `provider` / `base_url` to
/// `request`.
///
/// Every adapter sends through this, between its own defaults and
/// [`with_option_headers`], so the precedence matches upstream: provider
/// defaults, then attribution, then caller headers.
pub fn with_attribution_headers(
    request: reqwest::RequestBuilder,
    provider: &str,
    base_url: &str,
    options: &crate::types::SimpleStreamOptions,
) -> reqwest::RequestBuilder {
    let session = options
        .session_id
        .clone()
        .filter(|id| !id.is_empty())
        .or_else(session_id);
    set_headers(
        request,
        &provider_attribution_headers(provider, base_url, session.as_deref()),
    )
}

/// The HTTP client for one request: the caller-injected one (upstream
/// `fetch`), else the shared client.
pub fn client_for(options: &crate::types::SimpleStreamOptions) -> reqwest::Client {
    options.http_client.clone().unwrap_or_else(client)
}

/// Merge the OpenAI-compatible `samplingParams` layers (model, thinking level,
/// request) into a JSON request body, after the named fields so these keys
/// win (upstream `samplingParams`).
pub fn merge_sampling_params(
    payload: &mut serde_json::Value,
    model: &pi_protocol::Model,
    options: &crate::types::SimpleStreamOptions,
) {
    let meta = crate::model_meta::model_meta(model);
    let Some(params) =
        meta.resolve_sampling_params(options.reasoning, options.sampling_params.as_ref())
    else {
        return;
    };
    if let Some(object) = payload.as_object_mut() {
        for (key, value) in params {
            object.insert(key, value);
        }
    }
}

/// Turn `body` into the wire payload: optionally merge `samplingParams`, then
/// run the caller's `on_payload` hook (upstream order: params are built,
/// then `onPayload` may replace them).
pub async fn prepare_payload<B: serde::Serialize>(
    body: &B,
    model: &pi_protocol::Model,
    options: &crate::types::SimpleStreamOptions,
    merge_sampling: bool,
) -> Result<serde_json::Value, crate::types::StreamError> {
    let payload = serde_json::to_value(body)
        .map_err(|error| crate::types::StreamError::Malformed(error.to_string()))?;
    Ok(finish_payload(payload, model, options, merge_sampling).await)
}

/// [`prepare_payload`] for a body that is already a JSON value.
pub async fn finish_payload(
    mut payload: serde_json::Value,
    model: &pi_protocol::Model,
    options: &crate::types::SimpleStreamOptions,
    merge_sampling: bool,
) -> serde_json::Value {
    if merge_sampling {
        merge_sampling_params(&mut payload, model, options);
    }
    match &options.on_payload {
        Some(hook) => hook.apply(payload, model).await,
        None => payload,
    }
}

/// Send `request`, failing with [`StreamError::Timeout`] when no response
/// headers arrive within `options.timeout_ms`. The body stream is not bound by
/// the timeout: a long generation is a healthy response.
///
/// [`StreamError::Timeout`]: crate::types::StreamError::Timeout
pub async fn send(
    request: reqwest::RequestBuilder,
    options: &crate::types::SimpleStreamOptions,
) -> Result<reqwest::Response, crate::types::StreamError> {
    match options.timeout_ms.filter(|ms| *ms > 0) {
        Some(ms) => match tokio::time::timeout(Duration::from_millis(ms), request.send()).await {
            Ok(response) => Ok(response?),
            Err(_) => Err(crate::types::StreamError::Timeout(ms)),
        },
        None => Ok(request.send().await?),
    }
}

/// [`prepare_payload`] then [`send`] a JSON `POST`: the one place every HTTP
/// adapter finishes a request.
pub async fn send_json<B: serde::Serialize>(
    request: reqwest::RequestBuilder,
    body: &B,
    model: &pi_protocol::Model,
    options: &crate::types::SimpleStreamOptions,
    merge_sampling: bool,
) -> Result<reqwest::Response, crate::types::StreamError> {
    let payload = prepare_payload(body, model, options, merge_sampling).await?;
    send(request.json(&payload), options).await
}

/// The process session id recorded with [`set_session_id`], if any.
pub fn session_id() -> Option<String> {
    match SESSION_ID.read() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

/// Apply caller-supplied headers (upstream `options.headers`) after the
/// provider defaults: a `Some` value sets (overrides) the header, a `None`
/// value removes a default of the same name.
pub fn with_option_headers(
    request: reqwest::RequestBuilder,
    headers: &crate::types::ProviderHeaders,
) -> reqwest::RequestBuilder {
    if headers.is_empty() {
        return request;
    }
    let (client, built) = request.build_split();
    let Ok(mut built) = built else {
        // The builder already failed (bad URL / header). Its error cannot be
        // moved into a new builder, so return one that fails on `send` the
        // same way (an unparsable URL) instead of panicking here.
        return client.get("");
    };
    let map = built.headers_mut();
    for (name, value) in headers {
        let Ok(name) = reqwest::header::HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        match value {
            Some(value) => {
                if let Ok(value) = reqwest::header::HeaderValue::from_str(value) {
                    map.insert(name, value);
                }
            }
            None => {
                map.remove(name);
            }
        }
    }
    reqwest::RequestBuilder::from_parts(client, built)
}

/// Whether `base_url`'s host is exactly `host` (no sub/suffix match).
///
/// Hand-rolled rather than routed through `reqwest::Url` so a malformed URL
/// reads as "not this host" instead of panicking; the comparison is
/// case-insensitive because DNS is.
fn host_is(base_url: &str, host: &str) -> bool {
    let rest = base_url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(base_url);
    // The authority ends at the first `/`, `?` or `#`.
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // Strip `user:pass@` and `:port`.
    let authority = authority.rsplit('@').next().unwrap_or_default();
    let authority = authority.split(':').next().unwrap_or_default();
    authority.eq_ignore_ascii_case(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty environment, spelled out so each test reads as "with no env".
    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn a_shell_proxy_beats_the_setting() {
        // Upstream's `??=` means an exported proxy is never overwritten.
        let env = |key: &str| (key == "HTTPS_PROXY").then(|| "http://env-proxy:8080".into());
        assert_eq!(
            resolve_proxy(Some("http://settings-proxy:3128"), &env).as_deref(),
            Some("http://env-proxy:8080")
        );
    }

    #[test]
    fn https_proxy_outranks_http_proxy() {
        let env = |key: &str| match key {
            "HTTPS_PROXY" => Some("http://secure:2".into()),
            "HTTP_PROXY" => Some("http://plain:1".into()),
            _ => None,
        };
        assert_eq!(
            resolve_proxy(None, &env).as_deref(),
            Some("http://secure:2")
        );
    }

    #[test]
    fn the_setting_applies_when_the_environment_is_silent() {
        assert_eq!(
            resolve_proxy(Some("http://127.0.0.1:4780"), &no_env).as_deref(),
            Some("http://127.0.0.1:4780")
        );
    }

    #[test]
    fn blank_values_on_both_sides_mean_no_proxy() {
        let env = |key: &str| (key == "HTTPS_PROXY").then(|| "   ".to_string());
        assert_eq!(resolve_proxy(Some(""), &env), None);
        assert_eq!(resolve_proxy(Some("  "), &env), None);
        assert_eq!(resolve_proxy(None, &env), None);
    }

    #[test]
    fn surrounding_whitespace_is_trimmed() {
        assert_eq!(
            resolve_proxy(Some(" http://p:1 "), &no_env).as_deref(),
            Some("http://p:1")
        );
    }

    #[test]
    fn only_opencode_gets_session_headers() {
        let hosted = session_headers("custom", "https://opencode.ai/zen/go/v1", Some("sess-abc"));
        assert_eq!(
            hosted,
            vec![
                ("x-opencode-session", "sess-abc".to_string()),
                ("x-opencode-client", "pi".to_string()),
            ]
        );
        // The provider id alone is enough, whatever the base URL.
        assert_eq!(
            session_headers("opencode-go", "https://proxy.test/v1", Some("s")).len(),
            2
        );
        // A lookalike host, another host, or no session id: nothing.
        assert!(session_headers("x", "https://opencode.ai.evil.test/v1", Some("s")).is_empty());
        assert!(session_headers("x", "https://zen.opencode.ai/v1", Some("s")).is_empty());
        assert!(session_headers("opencode", "https://opencode.ai", None).is_empty());
        assert!(session_headers("opencode", "https://opencode.ai", Some("")).is_empty());
        assert!(host_is("HTTPS://OpenCode.AI/v1", OPENCODE_HOST));
        assert!(host_is("http://user:pw@opencode.ai:8443/v1", OPENCODE_HOST));
    }

    #[test]
    fn default_attribution_per_provider() {
        let names = |provider: &str, url: &str, on: bool| -> Vec<&'static str> {
            default_attribution_headers(provider, url, on)
                .into_iter()
                .map(|(name, _)| name)
                .collect()
        };
        assert_eq!(
            names("openrouter", "https://openrouter.ai/api/v1", true),
            [
                "HTTP-Referer",
                "X-OpenRouter-Title",
                "X-OpenRouter-Categories"
            ]
        );
        // `includes`, not host equality, for OpenRouter.
        assert_eq!(
            names("custom", "https://x.test/openrouter.ai/v1", true).len(),
            3
        );
        assert_eq!(
            names("nvidia", "https://integrate.api.nvidia.com/v1", true),
            ["X-BILLING-INVOKE-ORIGIN"]
        );
        assert_eq!(
            names("custom", "https://integrate.api.nvidia.com/v1", true).len(),
            1
        );
        for (provider, url) in [
            ("cloudflare-workers-ai", ""),
            ("cloudflare-ai-gateway", ""),
            (
                "custom",
                "https://api.cloudflare.com/client/v4/accounts/{ID}/ai",
            ),
            ("custom", "https://gateway.ai.cloudflare.com/v1/a/b"),
        ] {
            assert_eq!(
                names(provider, url, true),
                ["User-Agent"],
                "{provider} {url}"
            );
        }
        assert!(names("openai", "https://api.openai.com/v1", true).is_empty());
        assert!(names("openrouter", "https://openrouter.ai/api/v1", false).is_empty());
    }

    #[test]
    fn install_telemetry_precedence() {
        // PI_TELEMETRY wins over the setting; unset falls back to the
        // setting, then to enabled.
        assert!(!resolve_install_telemetry(Some("0"), Some(true)));
        assert!(!resolve_install_telemetry(Some(""), Some(true)));
        assert!(resolve_install_telemetry(Some("YES"), Some(false)));
        assert!(resolve_install_telemetry(Some("true"), None));
        assert!(!resolve_install_telemetry(None, Some(false)));
        assert!(resolve_install_telemetry(None, None));
    }

    #[test]
    fn attribution_headers_replace_adapter_defaults() {
        let client = reqwest::Client::new();
        let request = client
            .post("https://api.cloudflare.com/x")
            .header("user-agent", "adapter");
        let request = set_headers(request, &[("User-Agent", "pi-coding-agent".to_string())]);
        let built = request.build().unwrap();
        let values: Vec<_> = built.headers().get_all("user-agent").iter().collect();
        assert_eq!(values, ["pi-coding-agent"]);
    }
}
