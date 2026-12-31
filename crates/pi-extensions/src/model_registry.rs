//! The injection port behind `ctx.modelRegistry`.
//!
//! Why this is a port and not a field
//! -------------------------------
//!
//! Upstream hands every extension a [`ModelRegistry`] — the synchronous
//! facade over `ModelRuntime` (`packages/coding-agent/src/core/model-registry.ts`).
//! Seven of the ten installed packages read it, and the two heaviest uses are
//! hard dependencies: `pi-subagents` resolves a configured watchdog model with
//! `find()` / `getAvailable()` / `hasConfiguredAuth()` and then *streams* it
//! with `streamSimple()`, and `pi-web-access` builds its own answer request
//! from `getApiKeyAndHeaders()`.
//!
//! The values behind those calls — the built-in model catalog, the credential
//! store, the provider-auth resolver — live in `pi-ai`, which this crate
//! deliberately does not depend on (see [`crate::session_state`] for the same
//! split on the session surface). So the port is declared here and the crate
//! that owns `pi-ai` injects an implementation through
//! [`HostOptions::model_registry`](crate::HostOptions::model_registry).
//!
//! What the shim keeps
//! -------------------
//!
//! `stream` / `streamSimple` / `complete` never cross this port. They resolve
//! an api provider from the shim's own registry
//! (`__pi_sdk_resolve_api_provider`), which already covers both the built-in
//! apis (through the `host_pi_ai_stream_*` bridge) and any provider an
//! extension registered with `pi.registerApiProvider`. Routing them through
//! Rust a second time would be a second implementation of the same lookup.
//!
//! Extensions' own providers
//! -------------------------
//!
//! `pi.registerProvider` registrations are *not* part of this port either:
//! they live in the host's own `HostState`, and the host merges them into
//! every answer before the port is consulted (`getAll` concatenates, `find`
//! searches them first, `getRegisteredProviderConfig` reads them directly).
//! Only the credential resolution for such a provider is delegated back out —
//! the raw `apiKey` string may be a `$VAR` reference that only the embedder
//! can resolve — which is why every credential method takes the registered
//! key as an argument.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The shim's lazy source for `ctx.modelRegistry`.
///
/// Method-by-method mirror of the upstream facade's *data* half; the
/// streaming half stays in JS. Every method has a default that answers the
/// empty view, so a host that injects nothing still defines the object an
/// extension reads (`getAll() === []`, `find() === undefined`,
/// `getApiKeyAndHeaders() === {ok:false, error}`) rather than turning the
/// read into a `TypeError`.
#[async_trait]
pub trait ModelRegistryHost: Send + Sync + std::fmt::Debug + 'static {
    /// Every model this build knows, in the upstream `Model` shape
    /// (`getAll()`).
    ///
    /// The shape is upstream's own, because extensions read the values as
    /// such: `model.provider`, `model.id`, `model.api`, `model.contextWindow`,
    /// `model.maxTokens`, `model.input`, `model.cost`. A field the Rust
    /// catalog cannot carry is omitted rather than guessed — see
    /// [`crate::BuiltinModelCatalog`] — with the one exception of `input`,
    /// which upstream types as a required array and whose absence is a
    /// `TypeError` in the corpus (`pi-web-access` runs
    /// `model.input.includes("text")`). Implementations that cannot know the
    /// modalities report `["text"]`, which is the conservative truth rather
    /// than a crash.
    fn all_models(&self) -> Vec<Value> {
        Vec::new()
    }

    /// Upstream `ModelRegistry.getProviderDisplayName(provider)`.
    ///
    /// `None` means "the registry has no display name", and the shim answers
    /// the provider id, which is upstream's own `?? provider` fallback.
    fn display_name(&self, provider: &str) -> Option<String> {
        let _ = provider;
        None
    }

    /// `hasConfiguredAuth(model)` — whether the provider has a credential.
    ///
    /// `registered_api_key` is the raw `apiKey` from a `pi.registerProvider`
    /// config when the provider was registered by an extension, so a
    /// `$VAR` / `${VAR}` reference counts as configured only when the
    /// variable resolves.
    fn is_configured(&self, provider: &str, registered_api_key: Option<&str>) -> bool {
        let _ = (provider, registered_api_key);
        false
    }

    /// `getProviderAuthStatus(provider)` — upstream `AuthStatus`
    /// (`{configured, source?, label?}`).
    fn provider_auth_status(&self, provider: &str, registered_api_key: Option<&str>) -> Value {
        let _ = (provider, registered_api_key);
        serde_json::json!({"configured": false})
    }

    /// `getApiKeyAndHeaders(model)` — upstream `ResolvedRequestAuth`.
    ///
    /// `Ok` with `{ok:true, apiKey?, headers?, baseUrl?, env?}`, or
    /// `{ok:false, error}` with upstream's `No API key found for "<provider>"`
    /// message. Never rejects: upstream's own implementation catches and
    /// returns the error shape, which is what callers branch on.
    async fn api_key_and_headers(
        &self,
        provider: &str,
        registered_api_key: Option<&str>,
        registered_base_url: Option<&str>,
    ) -> Value {
        let _ = (provider, registered_api_key, registered_base_url);
        serde_json::json!({
            "ok": false,
            "error": format!("No API key found for \"{provider}\""),
        })
    }

    /// `getProviderAuth(provider)` — upstream `AuthResult | undefined`.
    async fn provider_auth(
        &self,
        provider: &str,
        registered_api_key: Option<&str>,
    ) -> Option<Value> {
        let _ = (provider, registered_api_key);
        None
    }

    /// `getApiKeyForProvider(provider)` — the resolved key, if any.
    async fn api_key_for_provider(
        &self,
        provider: &str,
        registered_api_key: Option<&str>,
    ) -> Option<String> {
        let _ = (provider, registered_api_key);
        None
    }

    /// `refresh(options)` — upstream `ModelsRefreshResult`
    /// (`{aborted, errors}`), where `errors` is a plain object keyed by
    /// provider rather than a `Map` (JSON has no `Map`, and the one caller in
    /// the corpus discards the result).
    async fn refresh(&self, options: Value) -> Value {
        let _ = options;
        serde_json::json!({"aborted": false, "errors": {}})
    }

    /// `classify(model, context, options)` through the host's built-in classifier APIs
    /// (`model-registry.ts:173`). `None` when the host has no implementation for `model.api`,
    /// so the shim answers its own `error` result. The result is upstream's `ClassifierResult`
    /// JSON (a failure is an `error` result, never a rejection).
    async fn classify(&self, model: Value, context: Value, options: Value) -> Option<Value> {
        let _ = (model, context, options);
        None
    }

    /// `generateImages(model, context, options)` through the host's built-in image APIs
    /// (`model-registry.ts:184`). `None` and the result shape as for [`Self::classify`], with
    /// upstream's `AssistantImages` JSON.
    async fn generate_images(&self, model: Value, context: Value, options: Value) -> Option<Value> {
        let _ = (model, context, options);
        None
    }
}

/// A credential resolved for one provider, in the `ResolvedRequestAuth` shape
/// upstream's `getApiKeyAndHeaders` returns.
///
/// A struct rather than a `json!` literal at every call site because the
/// omitted-vs-`null` distinction is load-bearing: an extension branching on
/// `auth.baseUrl` must see `undefined`, not `""`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedRequestAuth {
    /// `true` when a credential (or header-only config) was resolved.
    pub ok: bool,
    /// The resolved API key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Extra request headers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
    /// Per-credential base URL (GitHub Copilot, gateways).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Provider-scoped environment/config values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
    /// The failure, on the `ok:false` arm only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ResolvedRequestAuth {
    /// The `{ok:false, error}` arm, with upstream's message.
    pub fn failure(provider: &str) -> Self {
        Self {
            ok: false,
            error: Some(format!("No API key found for \"{provider}\"")),
            ..Self::default()
        }
    }

    /// The `{ok:true}` arm carrying at least one credential field.
    pub fn resolved(api_key: Option<String>) -> Self {
        Self {
            ok: true,
            api_key,
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_uninjected_port_answers_the_empty_view() {
        #[derive(Debug)]
        struct Empty;
        impl ModelRegistryHost for Empty {}

        let port = Empty;
        assert!(port.all_models().is_empty());
        assert!(!port.is_configured("anthropic", None));
        assert_eq!(
            port.provider_auth_status("anthropic", None),
            serde_json::json!({"configured": false})
        );
    }

    #[test]
    fn the_failure_arm_carries_upstreams_message() {
        let value = serde_json::to_value(ResolvedRequestAuth::failure("anthropic")).unwrap();
        assert_eq!(value["ok"], false);
        assert_eq!(value["error"], "No API key found for \"anthropic\"");
        assert!(value.get("apiKey").is_none(), "omitted, not null: {value}");
    }

    #[test]
    fn the_resolved_arm_omits_absent_fields() {
        let value =
            serde_json::to_value(ResolvedRequestAuth::resolved(Some("sk-1".into()))).unwrap();
        assert_eq!(value["ok"], true);
        assert_eq!(value["apiKey"], "sk-1");
        assert!(value.get("env").is_none());
        assert!(value.get("error").is_none());
    }
}
