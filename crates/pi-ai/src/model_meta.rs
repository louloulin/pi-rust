//! Request-shaping model metadata: upstream's `Model.reasoning`, `input`,
//! `thinkingLevelMap` and `compat`.
//!
//! `pi_protocol::Model` deliberately stays small (it has hundreds of literal
//! construction sites), so adapters look the metadata up here by
//! `(provider, model id)`:
//!
//! 1. runtime overrides registered from `models.json`
//!    ([`register_model_meta`]), then
//! 2. the generated built-in catalog
//!    ([`crate::providers::registry::find_model_spec`]).
//!
//! A model neither source knows yields [`ModelMeta::unknown`], whose
//! `reasoning` is `None`; [`ModelMeta::supports_reasoning`] then trusts the
//! caller's requested level, because the agent only requests reasoning for
//! models its own capability check accepted.

use std::collections::{BTreeMap, HashMap};
use std::sync::RwLock;

use pi_protocol::{Api, Model, ThinkingLevel};
use serde_json::{Map, Value};

use crate::providers::registry::{find_model_spec, find_provider};

/// Upstream `ThinkingLevelMap`: `Some(Some(v))` maps a level to the provider
/// value `v`, `Some(None)` is upstream's `null` (level unsupported), and a
/// missing key is upstream's `undefined` (use the default mapping).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThinkingLevelMap(BTreeMap<ThinkingLevel, Option<String>>);

impl ThinkingLevelMap {
    /// Build from `(level, value)` pairs.
    pub fn from_pairs<'a>(
        pairs: impl IntoIterator<Item = (ThinkingLevel, Option<&'a str>)>,
    ) -> Self {
        Self(
            pairs
                .into_iter()
                .map(|(level, value)| (level, value.map(str::to_string)))
                .collect(),
        )
    }

    /// Parse upstream's JSON object form (`{"off": null, "xhigh": "xhigh"}`).
    pub fn from_json(value: &Value) -> Self {
        let mut map = BTreeMap::new();
        if let Some(object) = value.as_object() {
            for (key, value) in object {
                if let Ok(level) = key.parse::<ThinkingLevel>() {
                    map.insert(level, value.as_str().map(str::to_string));
                }
            }
        }
        Self(map)
    }

    /// The raw entry: `None` = undefined, `Some(None)` = null.
    pub fn entry(&self, level: ThinkingLevel) -> Option<Option<&str>> {
        self.0.get(&level).map(|value| value.as_deref())
    }

    /// The mapped string, if the entry is a string.
    pub fn mapped(&self, level: ThinkingLevel) -> Option<&str> {
        self.entry(level).flatten()
    }

    /// True when the level is explicitly mapped to `null`.
    pub fn is_null(&self, level: ThinkingLevel) -> bool {
        matches!(self.entry(level), Some(None))
    }

    /// True when the map has no entries at all.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Upstream `Model.cost` (without `tiers`), in dollars per million tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ModelCostRates {
    /// Input price.
    pub input: f64,
    /// Output price.
    pub output: f64,
    /// Cache read price.
    pub cache_read: f64,
    /// Cache write price.
    pub cache_write: f64,
}

impl ModelCostRates {
    /// Read a `models.json` `cost` object; a missing price is `0`.
    pub fn from_json(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let price = |key: &str| object.get(key).and_then(Value::as_f64).unwrap_or(0.0);
        Some(Self {
            input: price("input"),
            output: price("output"),
            cache_read: price("cacheRead"),
            cache_write: price("cacheWrite"),
        })
    }
}

/// Upstream `Model.promptCache`: prompt-cache entry lifetimes in seconds,
/// per retention tier. A tier left `None` has no known lifetime.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PromptCacheTtls {
    /// `short` retention lifetime.
    pub short: Option<u64>,
    /// `long` retention lifetime.
    pub long: Option<u64>,
}

impl PromptCacheTtls {
    /// Anthropic's ephemeral cache: five minutes, one hour with `ttl: "1h"`.
    /// Upstream annotates only direct `anthropic-messages` models so cache
    /// warming does not assume the same behaviour through proxies.
    pub const ANTHROPIC: Self = Self {
        short: Some(300),
        long: Some(3600),
    };

    /// Read a `models.json` `promptCache` object.
    pub fn from_json(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let seconds = |key: &str| {
            object
                .get(key)
                .and_then(Value::as_f64)
                .filter(|n| *n > 0.0)
                .map(|n| n as u64)
        };
        Some(Self {
            short: seconds("short"),
            long: seconds("long"),
        })
    }
}

/// The metadata request builders need for one model.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelMeta {
    /// Upstream `Model.cost` in `$/M` tokens; `None` when no source prices
    /// the model.
    pub cost: Option<ModelCostRates>,
    /// Upstream `Model.promptCache`; `None` when the lifetime is unknown.
    pub prompt_cache: Option<PromptCacheTtls>,
    /// Upstream `Model.reasoning`; `None` when no source records it.
    pub reasoning: Option<bool>,
    /// Upstream `Model.input` contains `"image"`; `None` when unknown.
    pub input_image: Option<bool>,
    /// Upstream `Model.thinkingLevelMap`.
    pub thinking_level_map: ThinkingLevelMap,
    /// Upstream `Model.compat` (always an object; empty when absent).
    pub compat: Map<String, Value>,
    /// Upstream `Model.samplingParams`: default request-body parameters for
    /// OpenAI-compatible adapters (empty when absent).
    pub sampling_params: Map<String, Value>,
    /// Upstream `Model.samplingParamsByThinkingLevel`.
    pub sampling_params_by_thinking_level: BTreeMap<ThinkingLevel, Map<String, Value>>,
}

/// Runtime overrides keyed by `(provider, model id)`.
static OVERRIDES: RwLock<Option<HashMap<(String, String), ModelMeta>>> = RwLock::new(None);

/// Record metadata for a model the built-in catalog does not describe (or
/// describes differently), e.g. a `models.json` entry. Later registrations
/// replace earlier ones.
pub fn register_model_meta(provider: &str, model_id: &str, meta: ModelMeta) {
    let mut guard = match OVERRIDES.write() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard
        .get_or_insert_with(HashMap::new)
        .insert((provider.to_string(), model_id.to_string()), meta);
}

/// Metadata for `model`; see the module docs for the lookup order.
pub fn model_meta(model: &Model) -> ModelMeta {
    ModelMeta::lookup(&model.provider.0, &model.id)
}

impl ModelMeta {
    /// Metadata for a model no source describes.
    pub fn unknown() -> Self {
        Self::default()
    }

    /// Look up `(provider, model_id)`.
    pub fn lookup(provider: &str, model_id: &str) -> Self {
        let overridden = {
            let guard = match OVERRIDES.read() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard
                .as_ref()
                .and_then(|map| map.get(&(provider.to_string(), model_id.to_string())))
                .cloned()
        };
        let builtin = find_model_spec(provider, model_id).map(|spec| ModelMeta {
            reasoning: spec.reasoning,
            input_image: spec.input_image,
            thinking_level_map: ThinkingLevelMap::from_pairs(
                spec.thinking_level_map.iter().copied(),
            ),
            compat: spec
                .compat
                .and_then(|text| serde_json::from_str::<Map<String, Value>>(text).ok())
                .unwrap_or_default(),
            cost: spec.pricing.map(|pricing| ModelCostRates {
                input: pricing.input_usd(),
                output: pricing.output_usd(),
                cache_read: pricing.cache_read_usd(),
                cache_write: pricing.cache_write_usd(),
            }),
            prompt_cache: find_provider(provider)
                .filter(|spec| {
                    spec.id == "anthropic" && spec.model_api(model_id) == Api::AnthropicMessages
                })
                .map(|_| PromptCacheTtls::ANTHROPIC),
            ..ModelMeta::default()
        });
        match (overridden, builtin) {
            (Some(mut meta), Some(builtin)) => {
                // A models.json row that only overrides limits keeps the
                // catalog's capability data.
                meta.reasoning = meta.reasoning.or(builtin.reasoning);
                meta.input_image = meta.input_image.or(builtin.input_image);
                meta.cost = meta.cost.or(builtin.cost);
                meta.prompt_cache = meta.prompt_cache.or(builtin.prompt_cache);
                // Upstream merges an override map over the model's own.
                let mut merged = builtin.thinking_level_map.0;
                merged.extend(std::mem::take(&mut meta.thinking_level_map.0));
                meta.thinking_level_map = ThinkingLevelMap(merged);
                for (key, value) in builtin.compat {
                    meta.compat.entry(key).or_insert(value);
                }
                meta
            }
            (Some(meta), None) => meta,
            (None, Some(builtin)) => builtin,
            (None, None) => Self::unknown(),
        }
    }

    /// Upstream `model.reasoning`, falling back to "the caller asked for
    /// reasoning" when no source records the flag.
    pub fn supports_reasoning(&self, requested: Option<ThinkingLevel>) -> bool {
        self.reasoning
            .unwrap_or_else(|| requested.is_some_and(ThinkingLevel::is_reasoning))
    }

    /// Whether image input is accepted; unknown models are assumed to.
    pub fn supports_images(&self) -> bool {
        self.input_image.unwrap_or(true)
    }

    /// Upstream `resolveSamplingParams`: the model's `samplingParams`, then
    /// the entry for the effective thinking level, then the request's own,
    /// later layers overriding earlier ones. `None` when no layer exists.
    pub fn resolve_sampling_params(
        &self,
        requested: Option<ThinkingLevel>,
        request: Option<&Map<String, Value>>,
    ) -> Option<Map<String, Value>> {
        let level = self.clamp_thinking_level(requested.unwrap_or(ThinkingLevel::Off));
        let by_level = self.sampling_params_by_thinking_level.get(&level);
        if self.sampling_params.is_empty() && by_level.is_none() && request.is_none() {
            return None;
        }
        let mut merged = self.sampling_params.clone();
        for layer in by_level.into_iter().chain(request) {
            for (key, value) in layer {
                merged.insert(key.clone(), value.clone());
            }
        }
        Some(merged)
    }

    /// A boolean `compat` flag.
    pub fn compat_bool(&self, key: &str) -> Option<bool> {
        self.compat.get(key).and_then(Value::as_bool)
    }

    /// A string `compat` value.
    pub fn compat_str(&self, key: &str) -> Option<&str> {
        self.compat.get(key).and_then(Value::as_str)
    }

    /// A raw `compat` value.
    pub fn compat_value(&self, key: &str) -> Option<&Value> {
        self.compat.get(key)
    }

    /// Upstream `getSupportedThinkingLevels` (`packages/ai/src/models.ts`).
    pub fn supported_thinking_levels(
        &self,
        requested: Option<ThinkingLevel>,
    ) -> Vec<ThinkingLevel> {
        if !self.supports_reasoning(requested) {
            return vec![ThinkingLevel::Off];
        }
        ThinkingLevel::ALL
            .into_iter()
            .filter(|level| match self.thinking_level_map.entry(*level) {
                Some(None) => false,
                entry => {
                    !matches!(level, ThinkingLevel::Xhigh | ThinkingLevel::Max) || entry.is_some()
                }
            })
            .collect()
    }

    /// Upstream `clampThinkingLevel`: the requested level when supported,
    /// else the nearest supported level above it, else below it.
    pub fn clamp_thinking_level(&self, level: ThinkingLevel) -> ThinkingLevel {
        let available = self.supported_thinking_levels(Some(level));
        if available.contains(&level) {
            return level;
        }
        let all = ThinkingLevel::ALL;
        let index = all.iter().position(|l| *l == level).unwrap_or(0);
        all[index..]
            .iter()
            .chain(all[..index].iter().rev())
            .find(|candidate| available.contains(candidate))
            .copied()
            .unwrap_or_else(|| available.first().copied().unwrap_or(ThinkingLevel::Off))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(map: &[(ThinkingLevel, Option<&str>)]) -> ModelMeta {
        ModelMeta {
            reasoning: Some(true),
            thinking_level_map: ThinkingLevelMap::from_pairs(map.iter().copied()),
            ..ModelMeta::default()
        }
    }

    #[test]
    fn sampling_params_layer_model_level_request() {
        let object = |value: Value| value.as_object().cloned().unwrap();
        let mut meta = ModelMeta {
            reasoning: Some(true),
            sampling_params: object(serde_json::json!({"top_k": 20, "min_p": 0.1})),
            ..ModelMeta::default()
        };
        meta.sampling_params_by_thinking_level.insert(
            ThinkingLevel::High,
            object(serde_json::json!({"top_k": 40})),
        );
        let request = object(serde_json::json!({"min_p": 0.5}));
        let merged = meta
            .resolve_sampling_params(Some(ThinkingLevel::High), Some(&request))
            .unwrap();
        assert_eq!(merged["top_k"], 40);
        assert_eq!(merged["min_p"], 0.5);
        // Off picks no level entry.
        let off = meta.resolve_sampling_params(None, None).unwrap();
        assert_eq!(off["top_k"], 20);
        assert!(ModelMeta::default()
            .resolve_sampling_params(None, None)
            .is_none());
    }

    #[test]
    fn extended_levels_need_an_explicit_mapping() {
        let plain = meta(&[]);
        assert_eq!(
            plain.clamp_thinking_level(ThinkingLevel::Max),
            ThinkingLevel::High
        );
        let mapped = meta(&[(ThinkingLevel::Xhigh, Some("xhigh"))]);
        assert_eq!(
            mapped.clamp_thinking_level(ThinkingLevel::Max),
            ThinkingLevel::Xhigh
        );
        let no_off = meta(&[(ThinkingLevel::Off, None)]);
        assert_eq!(
            no_off.clamp_thinking_level(ThinkingLevel::Off),
            ThinkingLevel::Minimal
        );
    }
}
