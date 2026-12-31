//! [`BuiltinModelCatalog`] bridge over the static provider registry.
//!
//! `@earendil-works/pi-ai/compat` exports `getModels` / `getModel` /
//! `getProviders`, which upstream alias to the generated catalog reads in
//! `packages/ai/src/providers/all.ts`. Extensions use them at **module
//! scope** — `pi-llmgates-provider/dist/catalog.js` builds its id map as
//! `new Map(getModels("anthropic").map((m) => [m.id, m]))` while the module
//! is still evaluating — so the read has to be synchronous. The host
//! answers it through one injected global; this module is what supplies
//! that global's data.
//!
//! The shapes follow upstream `Model` (`packages/ai/src/providers/data/
//! *.json`) so extension code can read the same fields it would read in
//! TypeScript. Three of them are deliberately absent:
//!
//! * `input` — the input modalities per model. The Rust [`ModelSpec`]
//!   records no modality, and inventing one would let a gateway forward an
//!   image to a text-only model.
//! * `compat` — upstream's `supportsStrictMode` and friends.
//! * `thinkingLevelMap` — upstream's per-model effort mapping.
//!
//! `pi-llmgates-provider` is the reason this is acceptable rather than
//! merely a gap: its consumer does
//! `const parsed = parseModel(m); if (!parsed || !parsed.compat) continue;`
//! and re-derives reasoning from the model id, so a documented subset
//! degrades to upstream's own documented fallback instead of crashing.
//! See `docs/SDK_MODULES.md`.

use std::sync::Arc;

use pi_ai::providers::registry::{ModelSpec, ProviderSpec, BUILTIN_PROVIDERS};
use pi_extensions::BuiltinModelCatalog;
use serde_json::{json, Value};

/// Catalog backed by the compiled-in [`BUILTIN_PROVIDERS`] table.
///
/// The table is `&'static`, so there is nothing to lock and no way for the
/// answer to change while the process runs; the shim caches per provider
/// on the same assumption.
#[derive(Debug, Default, Clone, Copy)]
pub struct BuiltinModelCatalogBridge;

impl BuiltinModelCatalogBridge {
    /// The registry is a compile-time constant, so there is nothing to
    /// configure and `new` exists only to read as construction.
    pub fn new() -> Self {
        Self
    }
}

/// USD per 1M tokens from the registry's micro-USD figure.
///
/// Upstream's `cost` is a plain USD number; the registry stores micro-USD
/// to stay in integer arithmetic. The division is exact for every rate in
/// the table (all of them are whole USD, or USD to at most 3 decimal
/// places), so no rounding rule is needed.
const fn usd_per_million(micro_usd: u64) -> f64 {
    micro_usd as f64 / 1_000_000.0
}

fn cost_of(spec: &ModelSpec) -> Value {
    // Upstream's `cost` is always present; a model with no published rate
    // is four zeros rather than a missing object, so a consumer that adds
    // `cost.input * usage` does not have to null-check.
    let (input, output, cache_read, cache_write) = match spec.pricing.as_ref() {
        Some(pricing) => (
            usd_per_million(pricing.input_micro_usd),
            usd_per_million(pricing.output_micro_usd),
            usd_per_million(pricing.cache_read_micro_usd),
            usd_per_million(pricing.cache_write_micro_usd),
        ),
        None => (0.0, 0.0, 0.0, 0.0),
    };
    json!({
        "input": input,
        "output": output,
        "cacheRead": cache_read,
        "cacheWrite": cache_write,
    })
}

/// One model in the upstream `Model` shape.
fn model_to_json(provider: &ProviderSpec, spec: &ModelSpec) -> Value {
    json!({
        "id": spec.id,
        "name": spec.label,
        "api": provider.api.api_id(),
        "provider": provider.id,
        "baseUrl": provider.default_base_url,
        // `None` means "not recorded" upstream of the registry, and
        // upstream's own readers treat a missing flag as non-reasoning.
        // Emitting `false` rather than `null` keeps the field a boolean
        // for consumers that switch on it.
        "reasoning": spec.reasoning.unwrap_or(false),
        "cost": cost_of(spec),
        "contextWindow": spec.context_window,
        "maxTokens": spec.max_output_tokens,
    })
}

impl BuiltinModelCatalog for BuiltinModelCatalogBridge {
    fn models(&self, provider: &str) -> Option<Vec<Value>> {
        let spec = BUILTIN_PROVIDERS.iter().find(|spec| spec.id == provider)?;
        Some(
            spec.models
                .iter()
                .map(|model| model_to_json(spec, model))
                .collect(),
        )
    }

    fn provider_ids(&self) -> Vec<String> {
        BUILTIN_PROVIDERS
            .iter()
            .map(|spec| spec.id.to_string())
            .collect()
    }
}

/// The `Arc` the host options want.
pub fn builtin_model_catalog() -> Arc<dyn BuiltinModelCatalog> {
    Arc::new(BuiltinModelCatalogBridge::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registry_round_trips_through_the_upstream_shape() {
        let catalog = BuiltinModelCatalogBridge::new();
        let models = catalog.models("openai").expect("openai is built in");
        let first = &models[0];
        assert_eq!(first["api"], "openai-responses");
        assert_eq!(first["provider"], "openai");
        assert!(first["id"].is_string());
        assert!(first["name"].is_string());
        assert!(first["reasoning"].is_boolean());
        assert!(first["cost"]["input"].is_number());
        assert!(first["contextWindow"].is_number());
        assert!(first["maxTokens"].is_number());
    }

    #[test]
    fn pricing_is_usd_not_micro_usd() {
        // gpt-4 is 30/60 USD per 1M in the table, stored as 30_000_000.
        let catalog = BuiltinModelCatalogBridge::new();
        let models = catalog.models("azure-openai-responses").unwrap();
        let gpt4 = models.iter().find(|m| m["id"] == "gpt-4").unwrap();
        assert_eq!(gpt4["cost"]["input"], json!(30.0));
        assert_eq!(gpt4["cost"]["output"], json!(60.0));
    }

    #[test]
    fn an_unknown_provider_is_not_an_empty_list() {
        // Upstream `getBuiltinModels` returns `[]` for a provider it does
        // not know, but it cannot be *called* with one. The host global
        // distinguishes, and the shim maps the "unknown" answer onto the
        // empty list; a provider that exists but has no models is
        // indistinguishable, which matches upstream.
        assert!(BuiltinModelCatalogBridge::new().models("nope").is_none());
    }

    #[test]
    fn the_faux_provider_is_reachable() {
        // `faux` has no credential, so it is the one provider a test host
        // can always resolve.
        let models = BuiltinModelCatalogBridge::new().models("faux").unwrap();
        assert!(!models.is_empty());
        assert_eq!(models[0]["api"], "faux");
    }
}
