//! Built-in classifier model catalog — the Rust counterpart of upstream's
//! `CLASSIFIER_MODELS` (`models.generated.ts`) and the `typesafe` provider
//! (`providers/typesafe.ts`).
//!
//! The rows live in [`super::generated_catalog`], which
//! `scripts/parity/generate_model_catalog.py` regenerates from the same
//! `providers/data/*.json` files the TypeScript build loads. Never edit the
//! generated module by hand.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use pi_protocol::ProviderId;

use super::generated_catalog::CLASSIFIER_PROVIDERS;
use super::types::{
    ClassifierApi, ClassifierCost, ClassifierCostRates, ClassifierCostTier, ClassifierModel,
    KnownClassifierApi,
};
use crate::images::ImageModality;

/// One request-wide pricing tier of a [`ClassifierModelSpec`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClassifierTierSpec {
    /// The tier applies when the request input exceeds this many tokens.
    pub input_tokens_above: u64,
    /// `[input, output, cache_read, cache_write]` in USD per million tokens.
    pub rates: [f64; 4],
}

/// One classifier model row of the built-in catalog.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClassifierModelSpec {
    /// Model id sent on the wire.
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    /// Wire protocol.
    pub api: KnownClassifierApi,
    /// Service base URL (may carry `{ENV_VAR}` placeholders).
    pub base_url: &'static str,
    /// Whether the model accepts image input.
    pub input_image: bool,
    /// Context window in tokens.
    pub context_window: u32,
    /// `[input, output, cache_read, cache_write]` in USD per million tokens.
    pub rates: [f64; 4],
    /// Pricing tiers, lowest threshold first.
    pub tiers: &'static [ClassifierTierSpec],
}

impl ClassifierModelSpec {
    /// A row with zero pricing, text-only input and no tiers.
    pub const fn new(
        id: &'static str,
        name: &'static str,
        api: KnownClassifierApi,
        base_url: &'static str,
        context_window: u32,
    ) -> Self {
        Self {
            id,
            name,
            api,
            base_url,
            input_image: false,
            context_window,
            rates: [0.0; 4],
            tiers: &[],
        }
    }

    /// Set the base rates (`input`, `output`, `cacheRead`, `cacheWrite`).
    pub const fn with_rates(
        mut self,
        input: f64,
        output: f64,
        cache_read: f64,
        cache_write: f64,
    ) -> Self {
        self.rates = [input, output, cache_read, cache_write];
        self
    }

    /// Mark the model as accepting image input.
    pub const fn with_image_input(mut self) -> Self {
        self.input_image = true;
        self
    }

    /// Set the pricing tiers.
    pub const fn with_tiers(mut self, tiers: &'static [ClassifierTierSpec]) -> Self {
        self.tiers = tiers;
        self
    }
}

/// A provider that serves classifier models.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClassifierProviderSpec {
    /// Provider id (`typesafe`, `openai`, `openrouter`, ...).
    pub id: &'static str,
    /// Display name.
    pub display_name: &'static str,
    /// Credential env vars in priority order, as upstream's provider
    /// definition lists them.
    pub api_key_env: &'static [&'static str],
    /// The provider's classifier models.
    pub models: &'static [ClassifierModelSpec],
}

fn rates(values: [f64; 4]) -> ClassifierCostRates {
    ClassifierCostRates {
        input: values[0],
        output: values[1],
        cache_read: values[2],
        cache_write: values[3],
    }
}

impl ClassifierProviderSpec {
    /// The credential env vars for this provider: the chat registry's list
    /// when it has one (so `openai` and `openrouter` share their keys with
    /// chat), else the classifier catalog's own.
    pub fn api_key_env_vars(&self) -> &'static [&'static str] {
        let registered = crate::providers::registry::api_key_env_vars(self.id);
        if registered.is_empty() {
            self.api_key_env
        } else {
            registered
        }
    }

    /// The provider's models as runtime [`ClassifierModel`]s.
    pub fn classifier_models(&self) -> Vec<ClassifierModel> {
        self.models
            .iter()
            .map(|spec| ClassifierModel {
                id: spec.id.to_string(),
                name: spec.name.to_string(),
                api: ClassifierApi::Known(spec.api),
                provider: ProviderId::new(self.id),
                base_url: spec.base_url.to_string(),
                input: if spec.input_image {
                    vec![ImageModality::Text, ImageModality::Image]
                } else {
                    vec![ImageModality::Text]
                },
                cost: ClassifierCost {
                    rates: rates(spec.rates),
                    tiers: spec
                        .tiers
                        .iter()
                        .map(|tier| ClassifierCostTier {
                            input_tokens_above: tier.input_tokens_above,
                            rates: rates(tier.rates),
                        })
                        .collect(),
                },
                headers: BTreeMap::new(),
                context_window: spec.context_window,
            })
            .collect()
    }
}

/// Every provider that serves classifier models, in id order.
pub fn classifier_providers() -> &'static [ClassifierProviderSpec] {
    CLASSIFIER_PROVIDERS
}

/// The classifier provider with `id`.
pub fn find_classifier_provider(id: &str) -> Option<&'static ClassifierProviderSpec> {
    CLASSIFIER_PROVIDERS.iter().find(|spec| spec.id == id)
}

/// Upstream `CLASSIFIER_MODELS`: classifier models by provider id, then model
/// id. Built once, on first use, from the generated catalog.
pub static CLASSIFIER_MODELS: LazyLock<BTreeMap<String, BTreeMap<String, ClassifierModel>>> =
    LazyLock::new(|| {
        CLASSIFIER_PROVIDERS
            .iter()
            .map(|provider| {
                (
                    provider.id.to_string(),
                    provider
                        .classifier_models()
                        .into_iter()
                        .map(|model| (model.id.clone(), model))
                        .collect(),
                )
            })
            .collect()
    });

/// One classifier model by provider and id (upstream `CLASSIFIER_MODELS[p][id]`).
pub fn get_classifier_model(provider: &str, id: &str) -> Option<&'static ClassifierModel> {
    CLASSIFIER_MODELS.get(provider)?.get(id)
}

/// Credential env vars for classifier access through `provider`.
pub fn classifier_api_key_env_vars(provider: &str) -> &'static [&'static str] {
    find_classifier_provider(provider)
        .map(ClassifierProviderSpec::api_key_env_vars)
        .unwrap_or(&[])
}
