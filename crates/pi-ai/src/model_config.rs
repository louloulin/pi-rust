//! `models.json` schema — port of
//! `packages/coding-agent/src/core/model-config.ts`.
//!
//! The file is JSON with `//` comments and trailing commas (a leading BOM is
//! tolerated). [`validate_models_config`] checks the whole document against
//! the same schema upstream's typebox validator uses and reports one
//! `path: message` line per failure, with `.`-joined paths (array indices are
//! plain numbers, e.g. `providers.lumos.models.0.contextWindow`). Additional
//! properties are allowed, as in typebox.
//!
//! Two deliberate simplifications: `compat` is only checked to be an object
//! (upstream validates each flag), and the legacy snake_case spellings this
//! port used before (`context_window`, `max_output_tokens`, `base_url`) are
//! rewritten to their camelCase names before validation.

use std::collections::BTreeMap;

use async_trait::async_trait;
use pi_protocol::{Context, Model};
use serde_json::{Map, Value};

use crate::auth::config_value::{resolve_config_value, resolve_headers};
use crate::auth::types::ProviderEnv;
use crate::stream::{AssistantMessageEventStream, SharedStreamFn};
use crate::types::{ProviderHeaders, SimpleStreamOptions, StreamError};
use crate::StreamFn;

/// Default context window of a custom model (`provider-composer.ts`).
pub const DEFAULT_CONTEXT_WINDOW: u32 = 128_000;
/// Default max output tokens of a custom model (`provider-composer.ts`).
pub const DEFAULT_MAX_TOKENS: u32 = 16_384;

const THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Upstream `stripJsonComments(stripBom(content))`: drops `//` line comments
/// and trailing commas outside string literals.
pub fn strip_json_comments(input: &str) -> String {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    // Pass 1: comments.
    let mut no_comments = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                no_comments.push(c);
                while let Some(s) = chars.next() {
                    no_comments.push(s);
                    if s == '\\' {
                        if let Some(escaped) = chars.next() {
                            no_comments.push(escaped);
                        }
                    } else if s == '"' {
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'/') => {
                while let Some(&next) = chars.peek() {
                    if next == '\n' {
                        break;
                    }
                    chars.next();
                }
            }
            _ => no_comments.push(c),
        }
    }
    // Pass 2: trailing commas (`,` followed by whitespace then `}` / `]`).
    let chars: Vec<char> = no_comments.chars().collect();
    let mut out = String::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '"' {
            out.push(c);
            i += 1;
            while i < chars.len() {
                out.push(chars[i]);
                if chars[i] == '\\' && i + 1 < chars.len() {
                    out.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                i += 1;
                if chars[i - 1] == '"' {
                    break;
                }
            }
            continue;
        }
        if c == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && (chars[j] == '}' || chars[j] == ']') {
                i += 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Rewrite the legacy snake_case keys to the camelCase schema names.
pub fn normalize_legacy_keys(root: &mut Value) {
    fn rename(object: &mut Map<String, Value>, from: &str, to: &str) {
        if !object.contains_key(to) {
            if let Some(value) = object.remove(from) {
                object.insert(to.to_string(), value);
            }
        }
    }
    let Some(providers) = root.get_mut("providers").and_then(Value::as_object_mut) else {
        return;
    };
    for provider in providers.values_mut().filter_map(Value::as_object_mut) {
        rename(provider, "base_url", "baseUrl");
        if let Some(models) = provider.get_mut("models").and_then(Value::as_array_mut) {
            for model in models.iter_mut().filter_map(Value::as_object_mut) {
                rename(model, "context_window", "contextWindow");
                rename(model, "max_output_tokens", "maxTokens");
                rename(model, "label", "name");
                rename(model, "base_url", "baseUrl");
            }
        }
    }
}

struct Checker {
    errors: Vec<String>,
}

impl Checker {
    fn err(&mut self, path: &str, message: &str) {
        self.errors.push(format!("{path}: {message}"));
    }

    fn object<'a>(&mut self, value: &'a Value, path: &str) -> Option<&'a Map<String, Value>> {
        let object = value.as_object();
        if object.is_none() {
            self.err(path, "must be object");
        }
        object
    }

    fn non_empty_string(&mut self, value: &Value, path: &str) {
        match value.as_str() {
            Some("") => self.err(path, "must NOT have fewer than 1 characters"),
            Some(_) => {}
            None => self.err(path, "must be string"),
        }
    }

    fn boolean(&mut self, value: &Value, path: &str) {
        if !value.is_boolean() {
            self.err(path, "must be boolean");
        }
    }

    fn number(&mut self, value: &Value, path: &str) -> Option<f64> {
        let number = value.as_f64();
        if number.is_none() {
            self.err(path, "must be number");
        }
        number
    }

    fn positive_number(&mut self, value: &Value, path: &str) {
        if let Some(n) = self.number(value, path) {
            if n <= 0.0 {
                self.err(path, "must be > 0");
            }
        }
    }

    fn string_record(&mut self, value: &Value, path: &str) {
        if let Some(object) = self.object(value, path) {
            for (key, item) in object {
                if !item.is_string() {
                    self.err(&format!("{path}.{key}"), "must be string");
                }
            }
        }
    }

    fn optional<'a>(
        &mut self,
        object: &'a Map<String, Value>,
        key: &str,
        path: &str,
        check: impl FnOnce(&mut Self, &'a Value, &str),
    ) {
        if let Some(value) = object.get(key) {
            check(self, value, &format!("{path}.{key}"));
        }
    }

    fn thinking_level_map(&mut self, value: &Value, path: &str) {
        if let Some(object) = self.object(value, path) {
            for (key, item) in object {
                if !THINKING_LEVELS.contains(&key.as_str()) {
                    // typebox Record-of-enum rejects unknown keys.
                    self.err(
                        &format!("{path}.{key}"),
                        "must match a thinking level key (off, minimal, low, medium, high, xhigh, max)",
                    );
                } else if !(item.is_string() || item.is_null()) {
                    self.err(&format!("{path}.{key}"), "must be string or null");
                }
            }
        }
    }

    fn input(&mut self, value: &Value, path: &str) {
        let Some(items) = value.as_array() else {
            self.err(path, "must be array");
            return;
        };
        for (index, item) in items.iter().enumerate() {
            if !matches!(item.as_str(), Some("text" | "image")) {
                self.err(
                    &format!("{path}.{index}"),
                    "must be equal to one of: text, image",
                );
            }
        }
    }

    fn input_limits(&mut self, value: &Value, path: &str) {
        let Some(object) = self.object(value, path) else {
            return;
        };
        self.optional(object, "maxRequestBytes", path, |c, v, p| {
            if v.as_u64().is_none_or(|n| n < 1) {
                c.err(p, "must be integer >= 1");
            }
        });
        self.optional(object, "images", path, |c, v, p| {
            c.object(v, p);
        });
    }

    fn cost(&mut self, value: &Value, path: &str, partial: bool) {
        let Some(object) = self.object(value, path) else {
            return;
        };
        for key in ["input", "output", "cacheRead", "cacheWrite"] {
            match object.get(key) {
                Some(v) => {
                    self.number(v, &format!("{path}.{key}"));
                }
                None if !partial => self.err(
                    &format!("{path}.{key}"),
                    &format!("must have required property '{key}'"),
                ),
                None => {}
            }
        }
        self.optional(object, "tiers", path, |c, v, p| {
            let Some(tiers) = v.as_array() else {
                c.err(p, "must be array");
                return;
            };
            for (index, tier) in tiers.iter().enumerate() {
                let tier_path = format!("{p}.{index}");
                let Some(tier) = c.object(tier, &tier_path) else {
                    continue;
                };
                for key in [
                    "inputTokensAbove",
                    "input",
                    "output",
                    "cacheRead",
                    "cacheWrite",
                ] {
                    match tier.get(key) {
                        Some(n) => {
                            c.number(n, &format!("{tier_path}.{key}"));
                        }
                        None => c.err(
                            &format!("{tier_path}.{key}"),
                            &format!("must have required property '{key}'"),
                        ),
                    }
                }
            }
        });
    }

    fn prompt_cache(&mut self, value: &Value, path: &str) {
        if let Some(object) = self.object(value, path) {
            for (key, item) in object {
                if !matches!(key.as_str(), "short" | "long") {
                    self.err(
                        &format!("{path}.{key}"),
                        "must match a retention key (short, long)",
                    );
                } else {
                    self.positive_number(item, &format!("{path}.{key}"));
                }
            }
        }
    }

    fn sampling_by_level(&mut self, value: &Value, path: &str) {
        if let Some(object) = self.object(value, path) {
            for (key, item) in object {
                let item_path = format!("{path}.{key}");
                if !matches!(
                    key.as_str(),
                    "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
                ) {
                    continue;
                }
                self.object(item, &item_path);
            }
        }
    }

    /// Fields shared by a model definition and a model override.
    fn model_common(&mut self, object: &Map<String, Value>, path: &str, partial_cost: bool) {
        self.optional(object, "name", path, Self::non_empty_string);
        self.optional(object, "reasoning", path, Self::boolean);
        self.optional(object, "thinkingLevelMap", path, Self::thinking_level_map);
        self.optional(object, "input", path, Self::input);
        self.optional(object, "inputLimits", path, Self::input_limits);
        self.optional(object, "cost", path, |c, v, p| c.cost(v, p, partial_cost));
        self.optional(object, "promptCache", path, Self::prompt_cache);
        self.optional(object, "contextWindow", path, Self::positive_number);
        self.optional(object, "maxTokens", path, Self::positive_number);
        self.optional(object, "samplingParams", path, |c, v, p| {
            c.object(v, p);
        });
        self.optional(
            object,
            "samplingParamsByThinkingLevel",
            path,
            Self::sampling_by_level,
        );
        self.optional(object, "headers", path, Self::string_record);
        self.optional(object, "compat", path, |c, v, p| {
            c.object(v, p);
        });
    }

    fn provider(&mut self, object: &Map<String, Value>, path: &str) {
        self.optional(object, "name", path, Self::non_empty_string);
        self.optional(object, "baseUrl", path, Self::non_empty_string);
        self.optional(object, "apiKey", path, Self::non_empty_string);
        self.optional(object, "api", path, Self::non_empty_string);
        self.optional(object, "oauth", path, |c, v, p| {
            if v.as_str() != Some("radius") {
                c.err(p, "must be equal to constant \"radius\"");
            }
        });
        self.optional(object, "headers", path, Self::string_record);
        self.optional(object, "compat", path, |c, v, p| {
            c.object(v, p);
        });
        self.optional(object, "authHeader", path, Self::boolean);
        self.optional(object, "models", path, |c, v, p| {
            let Some(models) = v.as_array() else {
                c.err(p, "must be array");
                return;
            };
            for (index, model) in models.iter().enumerate() {
                let model_path = format!("{p}.{index}");
                let Some(model) = c.object(model, &model_path) else {
                    continue;
                };
                match model.get("id") {
                    Some(id) => c.non_empty_string(id, &format!("{model_path}.id")),
                    None => c.err(
                        &format!("{model_path}.id"),
                        "must have required property 'id'",
                    ),
                }
                c.optional(model, "api", &model_path, Self::non_empty_string);
                c.optional(model, "baseUrl", &model_path, Self::non_empty_string);
                c.model_common(model, &model_path, false);
            }
        });
        self.optional(object, "modelOverrides", path, |c, v, p| {
            if let Some(overrides) = c.object(v, p) {
                for (id, item) in overrides {
                    let item_path = format!("{p}.{id}");
                    if let Some(item) = c.object(item, &item_path) {
                        c.model_common(item, &item_path, true);
                    }
                }
            }
        });
    }
}

/// Validate a parsed `models.json` document. Empty means valid.
pub fn validate_models_config(root: &Value) -> Vec<String> {
    let mut checker = Checker { errors: Vec::new() };
    let Some(object) = root.as_object() else {
        checker.err("root", "must be object");
        return checker.errors;
    };
    if object.get("$schema").is_some_and(|v| !v.is_string()) {
        checker.err("$schema", "must be string");
    }
    match object.get("providers") {
        None => checker.err("providers", "must have required property 'providers'"),
        Some(providers) => {
            if let Some(providers) = checker.object(providers, "providers") {
                for (id, provider) in providers {
                    let path = format!("providers.{id}");
                    if let Some(provider) = checker.object(provider, &path) {
                        checker.provider(provider, &path);
                    }
                }
            }
        }
    }
    checker.errors
}

/// One `models[]` entry of a provider (already validated).
#[derive(Debug, Clone, Default)]
pub struct ModelDefinition {
    /// Model id.
    pub id: String,
    /// Display name.
    pub name: Option<String>,
    /// Per-model api override.
    pub api: Option<String>,
    /// Per-model base URL (carried for validation; the provider URL is used).
    pub base_url: Option<String>,
    /// `reasoning`.
    pub reasoning: Option<bool>,
    /// `thinkingLevelMap` as JSON.
    pub thinking_level_map: Option<Value>,
    /// `input` modalities.
    pub input: Option<Vec<String>>,
    /// `contextWindow`.
    pub context_window: Option<u32>,
    /// `maxTokens`.
    pub max_tokens: Option<u32>,
    /// `compat`.
    pub compat: Option<Map<String, Value>>,
    /// `samplingParams`.
    pub sampling_params: Option<Map<String, Value>>,
    /// `samplingParamsByThinkingLevel`.
    pub sampling_params_by_thinking_level: Option<Map<String, Value>>,
    /// `cost` as JSON (overrides may carry only some prices).
    pub cost: Option<Value>,
    /// `promptCache` as JSON.
    pub prompt_cache: Option<Value>,
}

/// One `modelOverrides` entry (same optional fields, no id / api).
pub type ModelOverride = ModelDefinition;

/// One provider of a validated `models.json`.
#[derive(Debug, Clone, Default)]
pub struct ProviderConfig {
    /// Provider id (the key in `providers`).
    pub id: String,
    /// `name`.
    pub name: Option<String>,
    /// `baseUrl`.
    pub base_url: Option<String>,
    /// `apiKey` (raw: literal, `$VAR` or `!command`).
    pub api_key: Option<String>,
    /// `api`.
    pub api: Option<String>,
    /// `oauth` was `"radius"`.
    pub oauth: bool,
    /// `headers` (raw values).
    pub headers: Option<BTreeMap<String, String>>,
    /// `compat`.
    pub compat: Option<Map<String, Value>>,
    /// `authHeader`.
    pub auth_header: Option<bool>,
    /// `models`.
    pub models: Vec<ModelDefinition>,
    /// `modelOverrides` in file order.
    pub model_overrides: Vec<(String, ModelOverride)>,
}

impl ProviderConfig {
    /// Whether `models` is absent or empty.
    pub fn has_no_models(&self) -> bool {
        self.models.is_empty()
    }
}

fn str_field(object: &Map<String, Value>, key: &str) -> Option<String> {
    object.get(key).and_then(Value::as_str).map(str::to_string)
}

fn count_field(object: &Map<String, Value>, key: &str) -> Option<u32> {
    object
        .get(key)
        .and_then(Value::as_f64)
        .map(|n| n.min(f64::from(u32::MAX)) as u32)
}

fn model_definition(object: &Map<String, Value>) -> ModelDefinition {
    ModelDefinition {
        id: str_field(object, "id").unwrap_or_default(),
        name: str_field(object, "name"),
        api: str_field(object, "api"),
        base_url: str_field(object, "baseUrl"),
        reasoning: object.get("reasoning").and_then(Value::as_bool),
        thinking_level_map: object.get("thinkingLevelMap").cloned(),
        input: object.get("input").and_then(Value::as_array).map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        }),
        context_window: count_field(object, "contextWindow"),
        max_tokens: count_field(object, "maxTokens"),
        compat: object.get("compat").and_then(Value::as_object).cloned(),
        sampling_params: object
            .get("samplingParams")
            .and_then(Value::as_object)
            .cloned(),
        sampling_params_by_thinking_level: object
            .get("samplingParamsByThinkingLevel")
            .and_then(Value::as_object)
            .cloned(),
        cost: object.get("cost").cloned(),
        prompt_cache: object.get("promptCache").cloned(),
    }
}

/// Extract typed providers from a document that passed
/// [`validate_models_config`].
pub fn parse_providers(root: &Value) -> Vec<ProviderConfig> {
    let Some(providers) = root.get("providers").and_then(Value::as_object) else {
        return Vec::new();
    };
    providers
        .iter()
        .filter_map(|(id, value)| {
            let object = value.as_object()?;
            Some(ProviderConfig {
                id: id.clone(),
                name: str_field(object, "name"),
                base_url: str_field(object, "baseUrl"),
                api_key: str_field(object, "apiKey"),
                api: str_field(object, "api"),
                oauth: object.get("oauth").and_then(Value::as_str) == Some("radius"),
                headers: object.get("headers").and_then(Value::as_object).map(|h| {
                    h.iter()
                        .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                        .collect()
                }),
                compat: object.get("compat").and_then(Value::as_object).cloned(),
                auth_header: object.get("authHeader").and_then(Value::as_bool),
                models: object
                    .get("models")
                    .and_then(Value::as_array)
                    .map(|models| {
                        models
                            .iter()
                            .filter_map(Value::as_object)
                            .map(model_definition)
                            .collect()
                    })
                    .unwrap_or_default(),
                model_overrides: object
                    .get("modelOverrides")
                    .and_then(Value::as_object)
                    .map(|overrides| {
                        overrides
                            .iter()
                            .filter_map(|(id, v)| {
                                let mut def = model_definition(v.as_object()?);
                                def.id = id.clone();
                                Some((id.clone(), def))
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            })
        })
        .collect()
}

/// Request decoration for a `models.json` provider: resolves its `headers`
/// (values may be `$VAR` / `!command`) and, with `authHeader`, adds
/// `Authorization: Bearer <apiKey>` on every request. Caller-supplied headers
/// win.
pub struct ConfigHeadersStreamFn {
    inner: SharedStreamFn,
    headers: Option<BTreeMap<String, String>>,
    auth_header_key: Option<String>,
    env: Option<ProviderEnv>,
}

impl ConfigHeadersStreamFn {
    /// Wrap `inner`. `auth_header_key` is the raw api key to send as a bearer
    /// token (resolved lazily), `None` when `authHeader` is off.
    pub fn shared(
        inner: SharedStreamFn,
        headers: Option<BTreeMap<String, String>>,
        auth_header_key: Option<String>,
        env: Option<ProviderEnv>,
    ) -> SharedStreamFn {
        std::sync::Arc::new(Self {
            inner,
            headers,
            auth_header_key,
            env,
        })
    }
}

#[async_trait]
impl StreamFn for ConfigHeadersStreamFn {
    async fn stream_simple(
        &self,
        model: &Model,
        ctx: &Context,
        options: &SimpleStreamOptions,
    ) -> Result<AssistantMessageEventStream, StreamError> {
        let mut merged: ProviderHeaders = resolve_headers(self.headers.as_ref(), self.env.as_ref())
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| (k, Some(v)))
            .collect();
        if let Some(raw) = &self.auth_header_key {
            let key = resolve_config_value(raw, self.env.as_ref())
                .filter(|key| !key.is_empty())
                .ok_or_else(|| {
                    StreamError::Malformed(format!("No API key found for \"{}\"", model.provider.0))
                })?;
            merged.insert("Authorization".to_string(), Some(format!("Bearer {key}")));
        }
        let mut options = options.clone();
        merged.extend(std::mem::take(&mut options.headers));
        options.headers = merged;
        self.inner.stream_simple(model, ctx, &options).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_and_trailing_commas_are_stripped_outside_strings() {
        let raw = "\u{feff}{\n // c\n \"a\": \"http://x//y,}\", // t\n \"b\": [1,2,],\n}";
        let value: Value = serde_json::from_str(&strip_json_comments(raw)).unwrap();
        assert_eq!(value["a"], "http://x//y,}");
        assert_eq!(value["b"], serde_json::json!([1, 2]));
    }

    #[test]
    fn schema_errors_use_dotted_paths() {
        let doc: Value = serde_json::from_str(
            r#"{"providers":{"p":{"apiKey":"","headers":{"a":1},"models":[{"contextWindow":0},{"id":"x","cost":{"input":1}}]}}}"#,
        )
        .unwrap();
        let errors = validate_models_config(&doc).join("\n");
        assert!(
            errors.contains("providers.p.apiKey: must NOT have fewer"),
            "{errors}"
        );
        assert!(
            errors.contains("providers.p.headers.a: must be string"),
            "{errors}"
        );
        assert!(
            errors.contains("providers.p.models.0.id: must have required"),
            "{errors}"
        );
        assert!(
            errors.contains("providers.p.models.0.contextWindow: must be > 0"),
            "{errors}"
        );
        assert!(
            errors.contains("providers.p.models.1.cost.output"),
            "{errors}"
        );
    }

    #[test]
    fn missing_providers_is_reported() {
        let errors = validate_models_config(&serde_json::json!({}));
        assert_eq!(
            errors,
            vec!["providers: must have required property 'providers'"]
        );
    }
}
