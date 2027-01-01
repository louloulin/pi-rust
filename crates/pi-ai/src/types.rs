//! `pi-ai` public types — `SimpleStreamOptions` and the error enum.

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[cfg(not(target_arch = "wasm32"))]
use ::reqwest;

pub use pi_protocol::ThinkingLevel;

/// Prompt-cache retention preference. Mirrors upstream `CacheRetention`
/// (`packages/ai/src/providers/model-schema.ts`). Providers map it to their
/// own knobs (`cache_control.ttl`, `prompt_cache_retention`, cache points);
/// unset resolves to [`CacheRetention::Short`] unless `PI_CACHE_RETENTION`
/// is `long` (see [`crate::cache::resolve_cache_retention`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheRetention {
    /// No prompt caching.
    None,
    /// Provider default retention (Anthropic 5 minutes).
    Short,
    /// Extended retention (Anthropic `ttl: "1h"`, OpenAI `24h`).
    Long,
}

/// Custom token budgets per thinking level, for token-budget providers.
/// Mirrors upstream `ThinkingBudgets` (`packages/ai/src/types.ts`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkingBudgets {
    /// Budget for [`ThinkingLevel::Minimal`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimal: Option<u32>,
    /// Budget for [`ThinkingLevel::Low`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub low: Option<u32>,
    /// Budget for [`ThinkingLevel::Medium`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub medium: Option<u32>,
    /// Budget for [`ThinkingLevel::High`] (also used for `xhigh` / `max`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub high: Option<u32>,
}

/// Provider-neutral tool selection. Mirrors upstream `ToolChoice`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolChoice {
    /// The model decides.
    Auto,
    /// No tool calls.
    None,
}

impl ToolChoice {
    /// Wire spelling shared by every provider that accepts a string choice.
    pub const fn as_str(self) -> &'static str {
        match self {
            ToolChoice::Auto => "auto",
            ToolChoice::None => "none",
        }
    }
}

/// Extra request headers. A `None` value suppresses a provider default
/// header of the same name (upstream `ProviderHeaders`).
pub type ProviderHeaders = std::collections::BTreeMap<String, Option<String>>;

/// Preferred transport for providers that support more than one. Mirrors
/// upstream `Transport` (`packages/ai/src/types.ts`); providers without
/// multiple transports ignore it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Transport {
    /// Server-sent events over HTTP.
    #[serde(rename = "sse")]
    Sse,
    /// One WebSocket per request.
    #[serde(rename = "websocket")]
    Websocket,
    /// WebSocket reused across requests of a session.
    #[serde(rename = "websocket-cached")]
    WebsocketCached,
    /// Provider default: WebSocket where supported, falling back to SSE.
    #[serde(rename = "auto")]
    Auto,
}

/// Future returned by a [`PayloadHook`].
pub type PayloadFuture = futures::future::BoxFuture<'static, Option<serde_json::Value>>;

/// Upstream `onPayload`: inspect or replace the provider request body before
/// it is sent. Returning `None` keeps the payload unchanged.
#[derive(Clone)]
pub struct PayloadHook(
    std::sync::Arc<dyn Fn(serde_json::Value, pi_protocol::Model) -> PayloadFuture + Send + Sync>,
);

impl PayloadHook {
    /// Wrap an async hook.
    pub fn new(
        hook: impl Fn(serde_json::Value, pi_protocol::Model) -> PayloadFuture + Send + Sync + 'static,
    ) -> Self {
        Self(std::sync::Arc::new(hook))
    }

    /// Wrap a synchronous hook.
    pub fn sync(
        hook: impl Fn(&serde_json::Value, &pi_protocol::Model) -> Option<serde_json::Value>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self(std::sync::Arc::new(move |payload, model| {
            let replaced = hook(&payload, &model);
            Box::pin(async move { replaced })
        }))
    }

    /// Run the hook; the replacement wins, `None` keeps `payload`.
    pub async fn apply(
        &self,
        payload: serde_json::Value,
        model: &pi_protocol::Model,
    ) -> serde_json::Value {
        match (self.0)(payload.clone(), model.clone()).await {
            Some(replacement) => replacement,
            None => payload,
        }
    }
}

impl std::fmt::Debug for PayloadHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PayloadHook(..)")
    }
}

/// Explicit parent telemetry context for the spans a logical request
/// produces (upstream `telemetryContext`). Providers carry it through; no
/// adapter opens spans of its own yet.
#[derive(Clone)]
pub struct TelemetryHandle(pub std::sync::Arc<dyn pi_telemetry::TelemetryContext>);

impl std::fmt::Debug for TelemetryHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TelemetryHandle(..)")
    }
}

/// Arbitrary JSON object, used for `samplingParams` and `metadata`.
pub type JsonMap = serde_json::Map<String, serde_json::Value>;

/// Options forwarded to a provider's streaming endpoint.
///
/// The Rust counterpart of upstream `SimpleStreamOptions`
/// (`packages/ai/src/types.ts`). Every field is optional and defaults to
/// "provider decides", so `SimpleStreamOptions::default()` keeps the old
/// behaviour.
#[derive(Debug, Clone, Default)]
pub struct SimpleStreamOptions {
    /// Sampling temperature (0–2). `None` lets the provider pick the default.
    pub temperature: Option<f32>,
    /// Maximum output tokens. `None` lets the provider cap it.
    pub max_tokens: Option<u32>,
    /// Abort signal — when cancelled the stream returns a partial
    /// `AssistantMessage` with `StopReason::Aborted`.
    pub signal: Option<AbortSignal>,
    /// Requested reasoning level. `None` and [`ThinkingLevel::Off`] both
    /// mean "no reasoning requested"; providers translate the level through
    /// [`crate::reasoning`].
    pub reasoning: Option<ThinkingLevel>,
    /// Custom budgets for token-budget providers.
    pub thinking_budgets: Option<ThinkingBudgets>,
    /// Prompt-cache retention preference.
    pub cache_retention: Option<CacheRetention>,
    /// Session id for prompt-cache keys and session-affinity headers. Falls
    /// back to the process session id recorded with
    /// [`crate::http::set_session_id`] when unset.
    pub session_id: Option<String>,
    /// Extra request headers, applied after the provider defaults.
    pub headers: ProviderHeaders,
    /// Provider-neutral tool choice.
    pub tool_choice: Option<ToolChoice>,
    /// Preferred transport (upstream `transport`). Honoured by
    /// `openai-codex-responses`; other adapters ignore it.
    pub transport: Option<Transport>,
    /// Hook that may inspect or replace the wire payload (upstream
    /// `onPayload`). Applied by every HTTP adapter right before sending.
    pub on_payload: Option<PayloadHook>,
    /// Provider-scoped environment values; they take precedence over the
    /// process environment (upstream `env`).
    pub env: Option<crate::auth::types::ProviderEnv>,
    /// HTTP client to send provider requests with, the counterpart of
    /// upstream's injectable `fetch`. Defaults to [`crate::http::client`].
    /// Does not affect WebSocket transports.
    #[cfg(not(target_arch = "wasm32"))]
    pub http_client: Option<reqwest::Client>,
    /// Time allowed for the response headers to arrive, in milliseconds
    /// (upstream `timeoutMs`). For WebSocket transports it is the idle
    /// timeout between frames.
    pub timeout_ms: Option<u64>,
    /// WebSocket connect timeout in milliseconds (upstream
    /// `websocketConnectTimeoutMs`).
    pub websocket_connect_timeout_ms: Option<u64>,
    /// Arbitrary sampling parameters merged into the request body of the
    /// OpenAI-compatible adapters (upstream `samplingParams`); they override
    /// the named request fields and the model's own `samplingParams`.
    pub sampling_params: Option<JsonMap>,
    /// Request metadata (upstream `metadata`). Providers read the fields
    /// they understand (Anthropic `user_id`) and ignore the rest.
    pub metadata: Option<JsonMap>,
    /// Explicit parent telemetry context (upstream `telemetryContext`).
    pub telemetry_context: Option<TelemetryHandle>,
}

/// Cancellation token compatible with both native (tokio) and WASM builds.
///
/// The type is conditionally constructed: native builds wrap a
/// `tokio_util::sync::CancellationToken`, WASM builds wrap a
/// `js_sys::Function` (the JS `AbortSignal.onabort` callback) so the JS host
/// can drive cancellation without a tokio context. Consumers that need to
/// check cancellation call [`AbortSignal::is_cancelled`]; providers that
/// need to *await* cancellation call [`AbortSignal::cancelled`].
#[derive(Clone, Default)]
pub struct AbortSignal {
    inner: Option<AbortSignalInner>,
}

#[derive(Clone)]
enum AbortSignalInner {
    /// Native handle backed by a `tokio_util::sync::CancellationToken`.
    #[cfg(not(target_arch = "wasm32"))]
    Native(tokio_util::sync::CancellationToken),
    /// WASM-side handle backed by a `js_sys::Function` invoked when
    /// cancellation is observed.
    #[cfg(target_arch = "wasm32")]
    Wasm(WasmAbortSignal),
}

#[cfg(target_arch = "wasm32")]
#[derive(Clone)]
struct WasmAbortSignal {
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl AbortSignal {
    /// Construct a never-cancelled signal.
    pub fn new() -> Self {
        Self { inner: None }
    }

    /// Wrap a native `CancellationToken`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn native(token: tokio_util::sync::CancellationToken) -> Self {
        Self {
            inner: Some(AbortSignalInner::Native(token)),
        }
    }

    /// Construct a WASM-side signal backed by a `cancelled` flag the JS
    /// host toggles.
    #[cfg(target_arch = "wasm32")]
    pub fn wasm(cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        Self {
            inner: Some(AbortSignalInner::Wasm(WasmAbortSignal { cancelled })),
        }
    }

    /// True when the signal has been triggered.
    pub fn is_cancelled(&self) -> bool {
        match &self.inner {
            #[cfg(not(target_arch = "wasm32"))]
            Some(AbortSignalInner::Native(token)) => token.is_cancelled(),
            #[cfg(target_arch = "wasm32")]
            Some(AbortSignalInner::Wasm(signal)) => {
                signal.cancelled.load(std::sync::atomic::Ordering::Relaxed)
            }
            None => false,
        }
    }

    /// Awaitable cancellation future.
    ///
    /// Native-only; WASM providers poll [`AbortSignal::is_cancelled`]
    /// between awaits because the WASM event loop has no native
    /// `select!`.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn cancelled(&self) {
        match &self.inner {
            Some(AbortSignalInner::Native(token)) => token.cancelled().await,
            None => std::future::pending().await,
        }
    }

    /// Trigger cancellation. Native signals backed by a `CancellationToken`
    /// flip their token; WASM signals are toggled by the host. A never-set
    /// signal (`AbortSignal::new()`) is a no-op.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn cancel(&self) {
        if let Some(AbortSignalInner::Native(token)) = &self.inner {
            token.cancel();
        }
    }
}

impl std::fmt::Debug for AbortSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AbortSignal")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl SimpleStreamOptions {
    /// Construct a default options value.
    pub fn new() -> Self {
        Self::default()
    }
}

// Custom serde for `SimpleStreamOptions` — `signal` cannot be serialized
// because `AbortSignal` wraps a non-serialisable token type.
#[derive(Serialize, Deserialize)]
struct SimpleStreamOptionsWire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "maxTokens")]
    max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning: Option<ThinkingLevel>,
    #[serde(
        rename = "thinkingBudgets",
        alias = "thinking_budgets",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    thinking_budgets: Option<ThinkingBudgets>,
    #[serde(
        rename = "cacheRetention",
        alias = "cache_retention",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    cache_retention: Option<CacheRetention>,
    #[serde(
        rename = "sessionId",
        alias = "session_id",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    session_id: Option<String>,
    #[serde(default, skip_serializing_if = "ProviderHeaders::is_empty")]
    headers: ProviderHeaders,
    #[serde(
        rename = "toolChoice",
        alias = "tool_choice",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    tool_choice: Option<ToolChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transport: Option<Transport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    env: Option<crate::auth::types::ProviderEnv>,
    #[serde(
        rename = "timeoutMs",
        alias = "timeout_ms",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    timeout_ms: Option<u64>,
    #[serde(
        rename = "websocketConnectTimeoutMs",
        alias = "websocket_connect_timeout_ms",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    websocket_connect_timeout_ms: Option<u64>,
    #[serde(
        rename = "samplingParams",
        alias = "sampling_params",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    sampling_params: Option<JsonMap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    metadata: Option<JsonMap>,
}

impl Serialize for SimpleStreamOptions {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        SimpleStreamOptionsWire {
            temperature: self.temperature,
            max_tokens: self.max_tokens,
            reasoning: self.reasoning,
            thinking_budgets: self.thinking_budgets,
            cache_retention: self.cache_retention,
            session_id: self.session_id.clone(),
            headers: self.headers.clone(),
            tool_choice: self.tool_choice,
            transport: self.transport,
            env: self.env.clone(),
            timeout_ms: self.timeout_ms,
            websocket_connect_timeout_ms: self.websocket_connect_timeout_ms,
            sampling_params: self.sampling_params.clone(),
            metadata: self.metadata.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SimpleStreamOptions {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = SimpleStreamOptionsWire::deserialize(deserializer)?;
        Ok(SimpleStreamOptions {
            temperature: raw.temperature,
            max_tokens: raw.max_tokens,
            signal: None,
            reasoning: raw.reasoning,
            thinking_budgets: raw.thinking_budgets,
            cache_retention: raw.cache_retention,
            session_id: raw.session_id,
            headers: raw.headers,
            tool_choice: raw.tool_choice,
            transport: raw.transport,
            env: raw.env,
            timeout_ms: raw.timeout_ms,
            websocket_connect_timeout_ms: raw.websocket_connect_timeout_ms,
            sampling_params: raw.sampling_params,
            metadata: raw.metadata,
            ..SimpleStreamOptions::default()
        })
    }
}

/// Server-supplied retry guidance carried by a non-2xx provider response.
///
/// This is the narrowed Rust counterpart of the `status` + `headers` pair
/// upstream's `ProviderError` hands to `utils/provider-retry.ts`: only the
/// two header signals [`crate::retry`] reads are kept, so the error type
/// stays transport-agnostic (and serialisable) instead of holding a
/// `reqwest::header::HeaderMap`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProviderRetryHint {
    /// `Retry-After-Ms`, or `Retry-After` (seconds or HTTP-date), in
    /// milliseconds.
    pub retry_after_ms: Option<u64>,
    /// `X-Should-Retry` override: `Some(true)` forces a retry, `Some(false)`
    /// suppresses one, `None` leaves the decision to the status code.
    pub should_retry: Option<bool>,
}

/// Errors a provider stream can produce.
#[derive(Debug, Error)]
pub enum StreamError {
    /// HTTP transport failure (DNS, TLS, timeout).
    ///
    /// Only constructed on native targets — the WASM build cannot use
    /// `reqwest` because its `mio` dependency does not compile on
    /// `wasm32-unknown-unknown`.
    #[cfg(not(target_arch = "wasm32"))]
    #[error("transport error: {0}")]
    Transport(#[from] reqwest::Error),
    /// Provider returned a non-2xx response. Carries the status, body and
    /// the response's retry guidance.
    #[error("provider returned {status}: {body}")]
    Provider {
        /// HTTP status code.
        status: u16,
        /// Response body, as read from the wire. Providers truncate it to
        /// `MAX_PROVIDER_ERROR_BODY_CHARS` (4000 characters) with
        /// `pi_ai::utils::error_body`.
        body: String,
        /// Retry guidance parsed from the response headers.
        hint: ProviderRetryHint,
    },
    /// Stream produced malformed SSE / JSON.
    #[error("malformed stream: {0}")]
    Malformed(String),
    /// No response headers arrived within `timeout_ms`.
    #[error("Request timed out after {0}ms")]
    Timeout(u64),
    /// Generation aborted by the caller.
    #[error("aborted")]
    Aborted,
    /// Underlying I/O error (e.g. file fixture read).
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl StreamError {
    /// A non-2xx provider response with no server retry guidance.
    pub fn provider(status: u16, body: impl Into<String>) -> Self {
        Self::Provider {
            status,
            body: body.into(),
            hint: ProviderRetryHint::default(),
        }
    }

    /// A non-2xx provider response carrying retry guidance parsed from its
    /// headers (`Retry-After-Ms`, `Retry-After`, `X-Should-Retry`).
    pub fn provider_with_hint(
        status: u16,
        body: impl Into<String>,
        hint: ProviderRetryHint,
    ) -> Self {
        Self::Provider {
            status,
            body: body.into(),
            hint,
        }
    }
}
