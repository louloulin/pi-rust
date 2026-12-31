//! Prompt-cache and session-affinity rules shared by the adapters.
//!
//! Upstream resolves the same retention preference in every API module
//! (`resolveCacheRetention`) and then maps it to the provider's own knobs:
//! Anthropic `cache_control` breakpoints, OpenAI `prompt_cache_key` /
//! `prompt_cache_retention`, Bedrock `cachePoint` blocks, Mistral
//! `prompt_cache_key`. The mapping helpers live here; adapters decide where
//! the markers go.

use serde_json::{json, Value};

use crate::types::{CacheRetention, SimpleStreamOptions};

/// Upstream `OPENAI_PROMPT_CACHE_KEY_MAX_LENGTH`.
pub const OPENAI_PROMPT_CACHE_KEY_MAX_LENGTH: usize = 64;

/// Upstream `resolveCacheRetention`: the explicit preference, else `long`
/// when `PI_CACHE_RETENTION=long`, else `short`.
pub fn resolve_cache_retention(options: &SimpleStreamOptions) -> CacheRetention {
    if let Some(retention) = options.cache_retention {
        return retention;
    }
    if crate::utils::provider_env::get_provider_env_value(
        "PI_CACHE_RETENTION",
        options.env.as_ref(),
    )
    .as_deref()
        == Some("long")
    {
        return CacheRetention::Long;
    }
    CacheRetention::Short
}

/// The session id for this request: the explicit option, else the process
/// session id recorded at startup ([`crate::http::set_session_id`]).
pub fn session_id(options: &SimpleStreamOptions) -> Option<String> {
    if let Some(id) = options.session_id.as_ref().filter(|id| !id.is_empty()) {
        return Some(id.clone());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::http::session_id()
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

/// Upstream `cacheSessionId`: the session id unless caching is off.
pub fn cache_session_id(options: &SimpleStreamOptions) -> Option<String> {
    match resolve_cache_retention(options) {
        CacheRetention::None => None,
        _ => session_id(options),
    }
}

/// Anthropic-style `cache_control` marker (`{"type":"ephemeral"}`, plus
/// `ttl: "1h"` for long retention where supported), or `None` when caching
/// is off. Upstream `getCacheControl` / `getCompatCacheControl`.
pub fn anthropic_cache_control(
    retention: CacheRetention,
    supports_long_retention: bool,
) -> Option<Value> {
    match retention {
        CacheRetention::None => None,
        CacheRetention::Long if supports_long_retention => {
            Some(json!({"type": "ephemeral", "ttl": "1h"}))
        }
        _ => Some(json!({"type": "ephemeral"})),
    }
}

/// Upstream `clampOpenAIPromptCacheKey`: at most 64 characters.
pub fn clamp_prompt_cache_key(key: &str) -> String {
    key.chars()
        .take(OPENAI_PROMPT_CACHE_KEY_MAX_LENGTH)
        .collect()
}

/// Bedrock `cachePoint` block for `retention` (never called for `none`).
pub fn bedrock_cache_point(retention: CacheRetention) -> Value {
    match retention {
        CacheRetention::Long => json!({"cachePoint": {"type": "default", "ttl": "1h"}}),
        _ => json!({"cachePoint": {"type": "default"}}),
    }
}

/// Session-affinity header layouts (upstream `SessionAffinityFormat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionAffinityFormat {
    /// `session_id`, `x-client-request-id` (+ `x-session-affinity` on
    /// completions).
    OpenAi,
    /// `x-client-request-id` (+ `x-session-affinity` on completions).
    OpenAiNoSession,
    /// `x-session-id`.
    OpenRouter,
}

impl SessionAffinityFormat {
    /// Parse upstream's spelling.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "openai" => Self::OpenAi,
            "openai-nosession" => Self::OpenAiNoSession,
            "openrouter" => Self::OpenRouter,
            _ => return None,
        })
    }
}

/// Session-affinity headers for `session_id`. `with_affinity` adds the
/// `x-session-affinity` header the completions API sends on top of the
/// Responses layout.
pub fn session_affinity_headers(
    format: SessionAffinityFormat,
    session_id: &str,
    with_affinity: bool,
) -> Vec<(&'static str, String)> {
    match format {
        SessionAffinityFormat::OpenRouter => vec![("x-session-id", session_id.to_string())],
        SessionAffinityFormat::OpenAi | SessionAffinityFormat::OpenAiNoSession => {
            let mut headers = Vec::new();
            if format == SessionAffinityFormat::OpenAi {
                headers.push(("session_id", session_id.to_string()));
            }
            headers.push(("x-client-request-id", session_id.to_string()));
            if with_affinity {
                headers.push(("x-session-affinity", session_id.to_string()));
            }
            headers
        }
    }
}

/// True for an OpenRouter model (by provider id or host).
pub fn is_openrouter(provider: &str, base_url: &str) -> bool {
    provider == "openrouter" || base_url.contains("openrouter.ai")
}
