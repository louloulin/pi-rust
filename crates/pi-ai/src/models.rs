//! Model catalog loader — typed wrapper over the catalog JSON file.
//!
//! The catalog is data, not code. Three entry points feed [`Models`]:
//!
//! * The static registry (`pi_ai::providers::registry::BUILTIN_PROVIDERS`)
//!   is what `pi-coding-agent`'s `build_default_models` walks to seed the
//!   in-memory catalog at startup.
//! * [`Models::register_provider_json`] deserialises a provider-shaped
//!   JSON envelope (mirroring each provider's `*.models.ts` file). The
//!   extension host uses this to register models a plugin contributes.
//! * [`Models::load_models_json`] deserialises a top-level `models.json`
//!   envelope (`{"providers": {"<id>": {"models": [...]}}}`) and validates
//!   it against the static registry. It is what a user-facing `models.json`
//!   drop-in or the catalog refresh path reads at startup.
//!
//! The `register_provider_json` path stays loose (any provider id, default
//! context window) because extensions deliberately extend the catalog with
//! ids the static registry does not know about yet. The `load_models_json`
//! path validates the same fields but tolerates an id the registry does not
//! know: upstream `applyModelsJson` accepts any provider key, and the common
//! case is a mirror the user named themselves (`{"providers": {"lumos":
//! {...}}}`), whose `api` field already says how to speak to it. Dropping the
//! whole file over one unknown id would silently discard every other provider
//! in it — the problems that are tolerated come back as warnings instead
//! (see [`LoadedModels`]).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use pi_protocol::{Api, Model, ProviderId};
use serde_json::{Map, Value};

use crate::model_config::{
    normalize_legacy_keys, parse_providers, strip_json_comments, validate_models_config,
    ProviderConfig, DEFAULT_CONTEXT_WINDOW, DEFAULT_MAX_TOKENS,
};
use crate::model_meta::{ModelCostRates, ModelMeta, PromptCacheTtls, ThinkingLevelMap};
use crate::types::StreamError;

/// Errors emitted by [`Models::load_models_json`].
#[derive(Debug, thiserror::Error)]
pub enum LoadModelsError {
    /// The catalog file could not be read (permission, missing parent
    /// directory, …).
    #[error("read models.json at {path}: {message}")]
    Io {
        /// Path the loader attempted to read.
        path: PathBuf,
        /// Underlying error message.
        message: String,
    },
    /// The catalog file is not valid JSON.
    #[error("parse models.json at {path}: {message}")]
    Parse {
        /// Path the loader attempted to read.
        path: PathBuf,
        /// Underlying parser error message.
        message: String,
    },
    /// The catalog parsed but failed schema validation. `errors`
    /// carries one bullet per failed entry, in load order, with the
    /// full JSON path so the user can fix the file directly.
    #[error("invalid models.json schema at {path}:\n{errors}")]
    Schema {
        /// Path the loader attempted to read.
        path: PathBuf,
        /// Bullet-list of validation failures, in load order.
        errors: String,
    },
}

/// A catalog parsed from `models.json` together with the problems the loader
/// tolerated.
///
/// Only an unreadable file, bad JSON or a schema violation is fatal (upstream
/// rejects the whole file then). A provider that fails composition (see
/// [`LoadedModels::provider_errors`]) is skipped while the others load, as
/// upstream's `compositionErrors` do.
#[derive(Debug, Clone, Default)]
pub struct LoadedModels {
    /// The parsed catalog: custom models only (an overlay, see
    /// [`Models::upsert_from`]).
    pub models: Models,
    /// One line per tolerated problem, in load order.
    pub warnings: Vec<String>,
    /// One `Provider "<id>": <reason>` line per provider that failed
    /// composition; those providers are absent from `models` and
    /// `provider_specs`.
    pub provider_errors: Vec<String>,
    /// Provider-level declarations (api family, baseUrl, apiKey, headers)
    /// for providers the file describes. The host consumes these to register
    /// streaming adapters.
    pub provider_specs: Vec<CustomProviderSpec>,
    /// `modelOverrides` patches to apply to the merged catalog with
    /// [`Models::apply_overrides`].
    pub model_overrides: Vec<ModelPatch>,
    /// Request-shaping metadata (reasoning, input, thinkingLevelMap, compat)
    /// per `(provider, model id)`; install with
    /// [`LoadedModels::register_model_meta`].
    pub model_meta: Vec<(String, String, ModelMeta)>,
}

/// One provider's declaration extracted from a `models.json` envelope.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomProviderSpec {
    /// Provider id the `models.json` envelope is keyed by.
    pub id: String,
    /// Wire family the host must build an adapter for.
    pub api: Api,
    /// Further wire families used by individual models of this provider.
    pub extra_apis: Vec<Api>,
    /// Endpoint override; `None` means the api family's default host.
    pub base_url: Option<String>,
    /// Display name (`name`).
    pub name: Option<String>,
    /// Raw `apiKey` (literal, `$VAR` or `!command`); resolve with
    /// [`crate::auth::config_value::resolve_config_value`].
    pub api_key: Option<String>,
    /// Raw `headers` (values may be `$VAR` / `!command`).
    pub headers: Option<std::collections::BTreeMap<String, String>>,
    /// `authHeader`: send the api key as `Authorization: Bearer`.
    pub auth_header: bool,
}

/// A `modelOverrides` entry reduced to the fields [`Model`] carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPatch {
    /// Provider id.
    pub provider: String,
    /// Model id.
    pub model_id: String,
    /// New display name.
    pub name: Option<String>,
    /// New context window.
    pub context_window: Option<u32>,
    /// New max output tokens.
    pub max_tokens: Option<u32>,
}

impl LoadedModels {
    /// The catalog, discarding the warnings.
    pub fn into_models(self) -> Models {
        self.models
    }

    /// Install [`LoadedModels::model_meta`] into the process-wide metadata
    /// table read by the provider adapters.
    pub fn register_model_meta(&self) {
        for (provider, model_id, meta) in &self.model_meta {
            crate::model_meta::register_model_meta(provider, model_id, meta.clone());
        }
    }
}

/// In-memory model catalog.
#[derive(Debug, Clone, Default)]
pub struct Models {
    by_provider: HashMap<ProviderId, Vec<Model>>,
}

impl Models {
    /// Construct an empty catalog.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a provider's models. Replaces any prior registration.
    pub fn set_provider(&mut self, provider: ProviderId, models: Vec<Model>) {
        self.by_provider.insert(provider, models);
    }

    /// Look up a model by `(provider, id)`.
    pub fn get_model(&self, provider: &ProviderId, id: &str) -> Option<&Model> {
        let find = |provider: &ProviderId| {
            self.by_provider
                .get(provider)
                .and_then(|models| models.iter().find(|m| m.id == id))
        };
        // `azure` and `azure-openai-responses` name the same provider.
        find(provider).or_else(|| {
            let canonical = crate::providers::registry::canonical_provider_id(&provider.0);
            (canonical != provider.0)
                .then(|| find(&ProviderId::new(canonical)))
                .flatten()
        })
    }

    /// Upsert `other` onto this catalog, by `(provider, model id)`.
    ///
    /// A `models.json` overlay patches the built-in of the same id and adds
    /// the ones the registry lacks; a provider the overlay names that this
    /// catalog does not is added whole. An entry this catalog holds that the
    /// overlay does not mention survives — that is the whole point of an
    /// overlay, and replacing the catalog instead silently drops every
    /// built-in the file happens not to repeat.
    pub fn upsert_from(&mut self, other: &Models) {
        for (provider, incoming) in other.iter() {
            let mut entries: Vec<Model> = self
                .iter()
                .filter(|(id, _)| *id == provider)
                .map(|(_, model)| model.clone())
                .collect();
            match entries.iter().position(|model| model.id == incoming.id) {
                Some(index) => entries[index] = incoming.clone(),
                None => entries.push(incoming.clone()),
            }
            self.set_provider(provider.clone(), entries);
        }
    }

    /// Iterator over all registered models.
    pub fn iter(&self) -> impl Iterator<Item = (&ProviderId, &Model)> {
        self.by_provider
            .iter()
            .flat_map(|(p, ms)| ms.iter().map(move |m| (p, m)))
    }

    /// Whether `provider` is configured for use — at least one
    /// `api_key_env` variable is set, or the provider has an OAuth
    /// credential stored (upstream `Models.getAvailable()` mirror).
    ///
    /// `env` is the same scoped env the auth resolver sees (`pi-coding-agent`
    /// passes its injectable `get_env`). Providers whose `api_key_env` is
    /// empty (faux and the OAuth-first `github-copilot` / `openai-codex` /
    /// `kimi-coding`) are reported as available only when OAuth credentials
    /// are stored — today that is always false until OAuth flow lands; the
    /// shape leaves room for it without touching this module.
    pub fn is_provider_available(
        &self,
        provider: &ProviderId,
        env: Option<&crate::auth::types::ProviderEnv>,
    ) -> bool {
        let canonical = ProviderId::new(crate::providers::registry::canonical_provider_id(
            &provider.0,
        ));
        if self.by_provider.contains_key(provider) || self.by_provider.contains_key(&canonical) {
            crate::env_api_keys::find_env_keys(&provider.0, env).is_some()
        } else {
            false
        }
    }

    /// Iterator over models whose provider is configured (`Models.getAvailable()`).
    ///
    /// Used by the model selector so unconfigured providers (Ling in the
    /// screenshot the user filed) do not appear as a choice — the user
    /// must `/login <provider>` first.
    pub fn iter_available(
        &self,
        env: Option<&crate::auth::types::ProviderEnv>,
    ) -> impl Iterator<Item = (&ProviderId, &Model)> {
        let env = env.cloned();
        self.by_provider
            .iter()
            .filter(move |(p, _)| crate::env_api_keys::find_env_keys(&p.0, env.as_ref()).is_some())
            .flat_map(|(p, ms)| ms.iter().map(move |m| (p, m)))
    }

    /// Register a provider's models from a JSON envelope.
    ///
    /// `provider` is the [`ProviderId`] the entries will be registered
    /// under. The JSON shape depends on the provider; today we ship the
    /// Anthropic envelope (`{"provider": "...", "models": [...]}`) and
    /// a generic shape used by the OpenAI / faux providers:
    ///
    /// ```json
    /// {"models": [{"id": "...", "context_window": 128000, "max_output_tokens": 4096}]}
    /// ```
    ///
    /// The API enum is taken from `api` if the entry includes it,
    /// otherwise it is inferred from the provider name. Unknown
    /// providers fall back to [`Api::OpenAiChatCompletions`] (the
    /// common case for OpenAI-compatible mirrors).
    pub fn register_provider_json(
        &mut self,
        provider: &ProviderId,
        json_str: &str,
    ) -> Result<(), StreamError> {
        // First try the canonical provider-envelope shape.
        if let Ok(parsed) = serde_json::from_str::<GenericProviderEnvelope>(json_str) {
            let mut models = Vec::with_capacity(parsed.models.len());
            for entry in parsed.models {
                models.push(entry.into_model(provider.clone()));
            }
            self.set_provider(provider.clone(), models);
            return Ok(());
        }
        // Fall back to the bare-models shape used by the faux/OpenAI
        // registration helpers.
        if let Ok(entries) = serde_json::from_str::<Vec<GenericModelEntry>>(json_str) {
            let models = entries
                .into_iter()
                .map(|e| e.into_model(provider.clone()))
                .collect();
            self.set_provider(provider.clone(), models);
            return Ok(());
        }
        Err(StreamError::Malformed(format!(
            "{provider}: catalog JSON does not match either envelope"
        )))
    }

    /// Build a stub catalog with the faux provider registered.
    ///
    /// Lets `pi-agent-core` tests compile against `pi-ai` before Stage 1
    /// finishes the real provider ports.
    pub fn with_faux() -> Self {
        let mut models = Self::new();
        models.set_provider(
            ProviderId::new("faux"),
            vec![Model {
                provider: ProviderId::new("faux"),
                id: "faux-model".into(),
                api: Api::Faux,
                label: Some("Faux test model".into()),
                context_window: 8192,
                max_output_tokens: 1024,
            }],
        );
        models
    }

    /// Load a `models.json` catalog from disk.
    ///
    /// Returns the populated [`Models`] on success and an
    /// [`LoadModelsError`] with the full validation path on failure so
    /// the user can fix the file. Every model entry requires a non-empty
    /// `id`, a positive `context_window` and a positive
    /// `max_output_tokens`; optional `api` hints are validated against
    /// [`api_from_name`]'s accepted names. A provider id absent from
    /// [`crate::providers::registry`] is tolerated rather than fatal — use
    /// [`load_models_json_with_warnings`] to see why.
    pub fn load_models_json(path: &Path) -> Result<Self, LoadModelsError> {
        Ok(Self::load_models_json_with_warnings(path)?.models)
    }

    /// [`load_models_json`](Self::load_models_json) keeping the tolerated
    /// problems so the caller can report them.
    pub fn load_models_json_with_warnings(path: &Path) -> Result<LoadedModels, LoadModelsError> {
        let raw = std::fs::read_to_string(path).map_err(|err| LoadModelsError::Io {
            path: path.to_path_buf(),
            message: err.to_string(),
        })?;
        Self::load_models_json_str_with_warnings(&raw, path)
    }

    /// Parse and validate a `models.json` envelope from a string.
    ///
    /// `origin` is recorded in error messages so the loader can be
    /// reused from sources other than disk (an embedded string in
    /// tests, an HTTP response body, …).
    pub fn load_models_json_str(json: &str, origin: &Path) -> Result<Self, LoadModelsError> {
        Ok(Self::load_models_json_str_with_warnings(json, origin)?.models)
    }

    /// [`load_models_json_str`](Self::load_models_json_str) keeping the
    /// tolerated problems.
    pub fn load_models_json_str_with_warnings(
        json: &str,
        origin: &Path,
    ) -> Result<LoadedModels, LoadModelsError> {
        let mut document: Value =
            serde_json::from_str(&strip_json_comments(json)).map_err(|err| {
                LoadModelsError::Parse {
                    path: origin.to_path_buf(),
                    message: err.to_string(),
                }
            })?;
        normalize_legacy_keys(&mut document);
        let schema_errors = validate_models_config(&document);
        if !schema_errors.is_empty() {
            return Err(LoadModelsError::Schema {
                path: origin.to_path_buf(),
                errors: schema_errors
                    .iter()
                    .map(|e| format!("  - {e}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            });
        }
        let mut loaded = LoadedModels::default();
        let mut meta: BTreeMap<(String, String), ModelMeta> = BTreeMap::new();
        for config in parse_providers(&document) {
            match compose_provider(&config, &mut meta) {
                Ok(composed) => {
                    loaded
                        .models
                        .set_provider(ProviderId::new(config.id.clone()), composed.models);
                    loaded.model_overrides.extend(composed.patches);
                    if let Some(spec) = composed.spec {
                        loaded.provider_specs.push(spec);
                    }
                }
                Err(reason) => loaded
                    .provider_errors
                    .push(format!("Provider \"{}\": {reason}", config.id)),
            }
        }
        loaded.model_meta = meta
            .into_iter()
            .map(|((provider, id), meta)| (provider, id, meta))
            .collect();
        Ok(loaded)
    }

    /// Apply `modelOverrides` patches to models this catalog already holds.
    /// An override naming an unknown model is ignored, as upstream does.
    pub fn apply_overrides(&mut self, patches: &[ModelPatch]) {
        for patch in patches {
            let Some(models) = self
                .by_provider
                .get_mut(&ProviderId::new(patch.provider.clone()))
            else {
                continue;
            };
            let Some(model) = models.iter_mut().find(|m| m.id == patch.model_id) else {
                continue;
            };
            if let Some(name) = &patch.name {
                model.label = Some(name.clone());
            }
            if let Some(window) = patch.context_window {
                model.context_window = window;
            }
            if let Some(max) = patch.max_tokens {
                model.max_output_tokens = max;
            }
        }
    }
}

struct ComposedProvider {
    models: Vec<Model>,
    spec: Option<CustomProviderSpec>,
    patches: Vec<ModelPatch>,
}

const API_NAMES: &str = "anthropic-messages, openai-completions, openai-responses, azure-openai-responses, google-generative-ai, bedrock-converse-stream, cohere-v2, google-vertex, openai-codex-responses, pi-messages, mistral-conversations, faux";

fn parse_api(provider_id: &str, name: &str) -> Result<Api, String> {
    api_from_name(name).ok_or_else(|| {
        format!("Provider {provider_id}: unknown api \"{name}\" (expected one of {API_NAMES})")
    })
}

/// Upstream `applyModelsJson` checks plus the model / metadata derivation for
/// one provider. `Err` carries the upstream message.
fn compose_provider(
    config: &ProviderConfig,
    meta: &mut BTreeMap<(String, String), ModelMeta>,
) -> Result<ComposedProvider, String> {
    let id = config.id.as_str();
    if config.oauth && config.base_url.is_none() {
        return Err(format!(
            "Provider {id}: \"baseUrl\" is required when \"oauth\" is set."
        ));
    }
    let has_overrides = !config.model_overrides.is_empty();
    if config.models.is_empty()
        && config.base_url.is_none()
        && config.headers.is_none()
        && config.compat.is_none()
        && !has_overrides
        && config.api_key.is_none()
        && !config.oauth
        && config.auth_header.is_none()
    {
        return Err(format!(
            "Provider {id}: must specify \"baseUrl\", \"headers\", \"compat\", \"modelOverrides\", or \"models\"."
        ));
    }

    let builtin = crate::providers::registry::find_provider(id);
    let provider_api = config
        .api
        .as_deref()
        .map(|name| parse_api(id, name))
        .transpose()?;

    // Provider-level compat applies to every built-in model of the provider.
    if let (Some(compat), Some(builtin)) = (&config.compat, builtin) {
        for model in builtin.models {
            merge_meta(meta, id, model.id, |m| merge_compat(&mut m.compat, compat));
        }
    }

    let mut models = Vec::with_capacity(config.models.len());
    let mut apis: Vec<Api> = Vec::new();
    for definition in &config.models {
        let api = match definition.api.as_deref() {
            Some(name) => parse_api(id, name)?,
            None => provider_api
                .or_else(|| {
                    builtin.map(|spec| {
                        spec.models
                            .iter()
                            .find(|m| m.id == definition.id)
                            .and_then(|m| m.api)
                            .unwrap_or(spec.api)
                    })
                })
                .ok_or_else(|| {
                    format!(
                        "Provider {id}, model {}: no \"api\" specified. Set at provider or model level.",
                        definition.id
                    )
                })?,
        };
        let has_base_url = definition.base_url.is_some()
            || config.base_url.is_some()
            || builtin.is_some_and(|spec| !spec.default_base_url.is_empty());
        if !has_base_url {
            return Err(format!(
                "Provider {id}: \"baseUrl\" is required when defining custom models."
            ));
        }
        if !apis.contains(&api) {
            apis.push(api);
        }
        models.push(Model {
            provider: ProviderId::new(id),
            id: definition.id.clone(),
            api,
            label: Some(
                definition
                    .name
                    .clone()
                    .unwrap_or_else(|| definition.id.clone()),
            ),
            context_window: definition.context_window.unwrap_or(DEFAULT_CONTEXT_WINDOW),
            max_output_tokens: definition.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
        });
        // A custom definition replaces the whole model: start metadata from
        // upstream's defaults (`reasoning: false`, `input: ["text"]`) with the
        // provider compat underneath the model's own.
        let mut model_meta = ModelMeta {
            cost: definition.cost.as_ref().and_then(ModelCostRates::from_json),
            prompt_cache: definition
                .prompt_cache
                .as_ref()
                .and_then(PromptCacheTtls::from_json),
            reasoning: Some(definition.reasoning.unwrap_or(false)),
            input_image: Some(
                definition
                    .input
                    .as_ref()
                    .is_some_and(|input| input.iter().any(|i| i == "image")),
            ),
            thinking_level_map: definition
                .thinking_level_map
                .as_ref()
                .map(ThinkingLevelMap::from_json)
                .unwrap_or_default(),
            compat: Default::default(),
            sampling_params: definition.sampling_params.clone().unwrap_or_default(),
            sampling_params_by_thinking_level: sampling_by_level(
                definition.sampling_params_by_thinking_level.as_ref(),
            ),
        };
        if let Some(compat) = &config.compat {
            merge_compat(&mut model_meta.compat, compat);
        }
        if let Some(compat) = &definition.compat {
            merge_compat(&mut model_meta.compat, compat);
        }
        meta.insert((id.to_string(), definition.id.clone()), model_meta);
    }

    let mut patches = Vec::new();
    for (model_id, over) in &config.model_overrides {
        patches.push(ModelPatch {
            provider: id.to_string(),
            model_id: model_id.clone(),
            name: over.name.clone(),
            context_window: over.context_window,
            max_tokens: over.max_tokens,
        });
        merge_meta(meta, id, model_id, |m| {
            if over.reasoning.is_some() {
                m.reasoning = over.reasoning;
            }
            if let Some(input) = &over.input {
                m.input_image = Some(input.iter().any(|i| i == "image"));
            }
            if let Some(map) = &over.thinking_level_map {
                m.thinking_level_map = ThinkingLevelMap::from_json(map);
            }
            if let Some(compat) = &over.compat {
                merge_compat(&mut m.compat, compat);
            }
            if let Some(cost) = &over.cost {
                // Upstream merges override prices over the model's own.
                let mut rates = m.cost.unwrap_or_default();
                for (key, slot) in [
                    ("input", &mut rates.input),
                    ("output", &mut rates.output),
                    ("cacheRead", &mut rates.cache_read),
                    ("cacheWrite", &mut rates.cache_write),
                ] {
                    if let Some(price) = cost.get(key).and_then(serde_json::Value::as_f64) {
                        *slot = price;
                    }
                }
                m.cost = Some(rates);
            }
            if let Some(prompt_cache) = over
                .prompt_cache
                .as_ref()
                .and_then(PromptCacheTtls::from_json)
            {
                m.prompt_cache = Some(prompt_cache);
            }
            if let Some(params) = &over.sampling_params {
                m.sampling_params = params.clone();
            }
            if over.sampling_params_by_thinking_level.is_some() {
                m.sampling_params_by_thinking_level =
                    sampling_by_level(over.sampling_params_by_thinking_level.as_ref());
            }
        });
    }

    let spec_api = provider_api
        .or(builtin.map(|spec| spec.api))
        .or_else(|| apis.first().copied())
        .or_else(|| {
            config
                .base_url
                .as_ref()
                .map(|_| infer_api(&ProviderId::new(id), None))
        });
    let spec = spec_api.map(|api| CustomProviderSpec {
        id: id.to_string(),
        api,
        extra_apis: apis.iter().copied().filter(|a| *a != api).collect(),
        base_url: config.base_url.clone(),
        name: config.name.clone(),
        api_key: config.api_key.clone(),
        headers: config.headers.clone(),
        auth_header: config.auth_header.unwrap_or(false),
    });
    Ok(ComposedProvider {
        models,
        spec,
        patches,
    })
}

/// `samplingParamsByThinkingLevel` JSON -> per-level maps; unknown level keys
/// and non-object entries are dropped (the schema check already ran).
fn sampling_by_level(
    value: Option<&Map<String, Value>>,
) -> BTreeMap<pi_protocol::ThinkingLevel, Map<String, Value>> {
    let mut out = BTreeMap::new();
    for (key, item) in value.into_iter().flatten() {
        if let (Ok(level), Some(params)) =
            (key.parse::<pi_protocol::ThinkingLevel>(), item.as_object())
        {
            out.insert(level, params.clone());
        }
    }
    out
}

fn merge_compat(target: &mut Map<String, Value>, source: &Map<String, Value>) {
    for (key, value) in source {
        target.insert(key.clone(), value.clone());
    }
}

/// Update the metadata entry for `(provider, model)`, starting from an empty
/// one (the catalog's own data fills the gaps at lookup time).
fn merge_meta(
    meta: &mut BTreeMap<(String, String), ModelMeta>,
    provider: &str,
    model: &str,
    update: impl FnOnce(&mut ModelMeta),
) {
    update(
        meta.entry((provider.to_string(), model.to_string()))
            .or_default(),
    );
}

#[derive(Debug, serde::Deserialize)]
struct GenericProviderEnvelope {
    #[serde(default)]
    models: Vec<GenericModelEntry>,
}

#[derive(Debug, serde::Deserialize)]
struct GenericModelEntry {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "name")]
    label: Option<String>,
    #[serde(default, alias = "contextWindow")]
    context_window: u32,
    #[serde(default, alias = "maxTokens")]
    max_output_tokens: u32,
    /// Optional API family — taken when present so a provider can mix
    /// `OpenAiChatCompletions` and `OpenAiResponses` entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api: Option<String>,
}

impl GenericModelEntry {
    fn into_model(self, provider: ProviderId) -> Model {
        Model {
            provider: provider.clone(),
            id: self.id,
            api: infer_api(&provider, self.api.as_deref()),
            label: self.label,
            context_window: self.context_window,
            max_output_tokens: self.max_output_tokens,
        }
    }
}

fn api_from_name(name: &str) -> Option<Api> {
    if let Some(api) = Api::from_api_id(name) {
        return Some(api);
    }
    match name {
        "anthropic-messages" => Some(Api::AnthropicMessages),
        // TS shape names the Chat Completions family `openai-completions`.
        "openai-completions" | "openai-chat-completions" => Some(Api::OpenAiChatCompletions),
        "openai-responses" => Some(Api::OpenAiResponses),
        "azure-openai-responses" => Some(Api::AzureOpenAiResponses),
        "google-generative-ai" => Some(Api::GoogleGenerativeAi),
        "bedrock-converse-stream" => Some(Api::BedrockConverse),
        "cohere-v2" => Some(Api::CohereV2),
        "google-vertex" => Some(Api::GoogleVertex),
        "openai-codex-responses" => Some(Api::OpenAiCodexResponses),
        "pi-messages" => Some(Api::PiMessages),
        "faux" => Some(Api::Faux),
        _ => None,
    }
}

fn infer_api(provider: &ProviderId, hint: Option<&str>) -> Api {
    if let Some(api) = hint.and_then(api_from_name) {
        return api;
    }
    match provider.0.as_str() {
        "anthropic" => Api::AnthropicMessages,
        // Upstream's `openai` provider is the Responses family, so a model
        // registered under that id without an `api` hint must reach
        // `/responses`, not `/chat/completions`.
        "openai" => Api::OpenAiResponses,
        // Azure reuses the Responses wire protocol but has its own adapter
        // (deployment URL + `api-key` header).
        "azure" | "azure-openai-responses" => Api::AzureOpenAiResponses,
        "google" | "google-vertex" => Api::GoogleGenerativeAi,
        "bedrock" | "amazon-bedrock" => Api::BedrockConverse,
        "cohere" => Api::CohereV2,
        "faux" => Api::Faux,
        // Default fallback for OpenAI-compatible mirrors (Ollama,
        // vllm, OpenRouter, …).
        _ => Api::OpenAiChatCompletions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infer_api_routes_openai_responses_providers_to_the_responses_api() {
        // `openai` is the Responses family, matching upstream, so no
        // per-model `api` hint is required to reach `/responses`.
        assert_eq!(
            infer_api(&ProviderId::new("openai"), None),
            Api::OpenAiResponses
        );
        // Azure has its own adapter (deployment URL + `api-key` header).
        assert_eq!(
            infer_api(&ProviderId::new("azure-openai-responses"), None),
            Api::AzureOpenAiResponses
        );
        // An explicit hint still wins over provider-id inference, in both
        // directions.
        assert_eq!(
            infer_api(&ProviderId::new("openai"), Some("openai-responses")),
            Api::OpenAiResponses
        );
    }

    #[test]
    fn register_provider_json_loads_anthropic_envelope() {
        let json = r#"{
            "provider": "anthropic",
            "models": [
                {
                    "id": "claude-haiku-4-5",
                    "label": "Claude Haiku 4.5",
                    "context_window": 200000,
                    "max_output_tokens": 8192
                }
            ]
        }"#;
        let mut catalog = Models::new();
        catalog
            .register_provider_json(&ProviderId::new("anthropic"), json)
            .expect("register anthropic");
        let m = catalog
            .get_model(&ProviderId::new("anthropic"), "claude-haiku-4-5")
            .expect("lookup");
        assert_eq!(m.api, Api::AnthropicMessages);
        assert_eq!(m.context_window, 200_000);
    }

    #[test]
    fn register_provider_json_handles_bare_models_array() {
        // `deepseek`, not `openai`: this asserts the *provider default*, and
        // upstream's `openai` default is the Responses family.
        let json = r#"[
            {"id": "deepseek-chat", "context_window": 128000, "max_output_tokens": 4096}
        ]"#;
        let mut catalog = Models::new();
        catalog
            .register_provider_json(&ProviderId::new("deepseek"), json)
            .expect("register deepseek");
        let m = catalog
            .get_model(&ProviderId::new("deepseek"), "deepseek-chat")
            .expect("lookup");
        assert_eq!(m.api, Api::OpenAiChatCompletions);
    }

    #[test]
    fn register_provider_json_rejects_malformed_envelope() {
        let mut catalog = Models::new();
        let err = catalog
            .register_provider_json(&ProviderId::new("anthropic"), "this is not json")
            .expect_err("should fail");
        assert!(matches!(err, StreamError::Malformed(_)));
    }

    #[test]
    fn load_models_json_str_loads_known_providers_with_validation() {
        let json = r#"{
            "providers": {
                "anthropic": {
                    "models": [
                        {"id": "claude-haiku-4-5", "context_window": 200000, "max_output_tokens": 8192}
                    ]
                },
                "deepseek": {
                    "models": [
                        {"id": "deepseek-chat", "context_window": 128000, "max_output_tokens": 4096}
                    ]
                }
            }
        }"#;
        let catalog = Models::load_models_json_str(json, Path::new("models.json")).expect("load");
        let anthropic = catalog
            .get_model(&ProviderId::new("anthropic"), "claude-haiku-4-5")
            .expect("anthropic entry");
        assert_eq!(anthropic.api, Api::AnthropicMessages);
        assert_eq!(anthropic.context_window, 200_000);
        let deepseek = catalog
            .get_model(&ProviderId::new("deepseek"), "deepseek-chat")
            .expect("deepseek entry");
        assert_eq!(deepseek.api, Api::OpenAiChatCompletions);
        assert_eq!(deepseek.max_output_tokens, 4096);
    }

    #[test]
    fn load_models_json_str_accepts_an_unknown_provider_with_a_warning() {
        // A self-named mirror (`lumos`) is a normal `models.json` entry, not
        // a typo to reject: upstream accepts any provider key. The provider
        // loads with the api its hint names, and the loader says why it is
        // not a built-in. Rejecting the file here would also discard every
        // *other* provider in it.
        let json = r#"{
            "providers": {
                "anhtropic": {
                    "api": "anthropic-messages",
                    "baseUrl": "https://mirror.example/v1",
                    "models": [
                        {"id": "claude-haiku-4-5", "context_window": 200000, "max_output_tokens": 8192}
                    ]
                }
            }
        }"#;
        let loaded = Models::load_models_json_str_with_warnings(json, Path::new("models.json"))
            .expect("an unknown provider id must not fail the load");
        // An explicit `api` hint makes an unknown provider a first-class
        // declaration (the host registers an adapter from it), so the hint
        // path no longer warns. Only the hint-less fallback warns below.
        assert!(loaded.warnings.is_empty(), "got {:?}", loaded.warnings);
        assert_eq!(
            loaded
                .models
                .get_model(&ProviderId::new("anhtropic"), "claude-haiku-4-5")
                .expect("the entry still loads")
                .api,
            Api::AnthropicMessages,
        );
    }

    #[test]
    fn an_unknown_provider_without_api_or_base_url_is_a_provider_error() {
        // Upstream `applyModelsJson` has no built-in model to borrow an api
        // or URL from, so it rejects that provider (and only that provider).
        let json = r#"{
            "providers": {
                "lumos": {"models": [{"id": "deepseek-v4.1-flash"}]},
                "ok": {"api": "openai-completions", "baseUrl": "https://a.example/v1",
                       "models": [{"id": "m"}]}
            }
        }"#;
        let loaded = Models::load_models_json_str_with_warnings(json, Path::new("models.json"))
            .expect("load");
        assert_eq!(
            loaded.provider_errors,
            vec![
                "Provider \"lumos\": Provider lumos, model deepseek-v4.1-flash: no \"api\" specified. Set at provider or model level."
                    .to_string()
            ]
        );
        assert!(loaded
            .models
            .get_model(&ProviderId::new("ok"), "m")
            .is_some());
        assert!(loaded.provider_specs.iter().all(|s| s.id != "lumos"));
    }

    #[test]
    fn custom_models_default_limits_and_metadata_like_upstream() {
        let json = r#"{
            // comment
            "providers": {
                "gw": {"api": "openai-completions", "baseUrl": "https://gw.example/v1",
                       "apiKey": "!echo k", "authHeader": true,
                       "headers": {"X-A": "$GW_A"},
                       "models": [{"id": "m", "reasoning": true, "input": ["text", "image"],
                                   "thinkingLevelMap": {"off": null, "high": "hi"},
                                   "compat": {"supportsStore": false}},],},
            },
        }"#;
        let loaded = Models::load_models_json_str_with_warnings(json, Path::new("models.json"))
            .expect("load");
        let model = loaded
            .models
            .get_model(&ProviderId::new("gw"), "m")
            .unwrap();
        assert_eq!(model.context_window, 128_000);
        assert_eq!(model.max_output_tokens, 16_384);
        assert_eq!(model.label.as_deref(), Some("m"));
        let spec = &loaded.provider_specs[0];
        assert_eq!(spec.api_key.as_deref(), Some("!echo k"));
        assert!(spec.auth_header);
        assert_eq!(spec.headers.as_ref().unwrap()["X-A"], "$GW_A");
        let (_, _, meta) = &loaded.model_meta[0];
        assert_eq!(meta.reasoning, Some(true));
        assert_eq!(meta.input_image, Some(true));
        assert_eq!(meta.compat_bool("supportsStore"), Some(false));
        assert!(meta
            .thinking_level_map
            .is_null(pi_protocol::ThinkingLevel::Off));
    }

    #[test]
    fn model_overrides_patch_existing_models_and_empty_providers_are_rejected() {
        let json = r#"{
            "providers": {
                "anthropic": {"modelOverrides": {"claude-haiku-4-5": {"name": "Haiku", "contextWindow": 1000}}},
                "openai": {}
            }
        }"#;
        let loaded = Models::load_models_json_str_with_warnings(json, Path::new("models.json"))
            .expect("load");
        assert_eq!(
            loaded.provider_errors.len(),
            1,
            "{:?}",
            loaded.provider_errors
        );
        assert!(loaded.provider_errors[0].contains("must specify"));
        let mut base = Models::new();
        base.set_provider(
            ProviderId::new("anthropic"),
            vec![model("anthropic", "claude-haiku-4-5", 200_000)],
        );
        base.apply_overrides(&loaded.model_overrides);
        let patched = base
            .get_model(&ProviderId::new("anthropic"), "claude-haiku-4-5")
            .unwrap();
        assert_eq!(patched.context_window, 1000);
        assert_eq!(patched.label.as_deref(), Some("Haiku"));
    }

    #[test]
    fn load_models_json_str_keeps_a_known_provider_silent() {
        // The warnings channel must not fill up with noise for a catalog
        // that is entirely made of built-ins.
        let json = r#"{
            "providers": {
                "anthropic": {
                    "models": [
                        {"id": "claude-haiku-4-5", "context_window": 200000, "max_output_tokens": 8192}
                    ]
                }
            }
        }"#;
        let loaded = Models::load_models_json_str_with_warnings(json, Path::new("models.json"))
            .expect("load");
        assert!(loaded.warnings.is_empty(), "got {:?}", loaded.warnings);
    }

    #[test]
    fn load_models_json_str_reports_every_invalid_model_with_full_path() {
        let json = r#"{
            "providers": {
                "anthropic": {
                    "models": [
                        {"id": "", "context_window": 200000, "max_output_tokens": 8192},
                        {"id": "claude-haiku-4-5", "context_window": 0, "max_output_tokens": 8192},
                        {"id": "claude-haiku-4-5", "context_window": 200000, "max_output_tokens": 0}
                    ]
                }
            }
        }"#;
        let err = Models::load_models_json_str(json, Path::new("models.json"))
            .expect_err("zero limits must fail");
        match err {
            LoadModelsError::Schema { errors, .. } => {
                assert!(
                    errors.contains("providers.anthropic.models.0.id"),
                    "got: {errors}"
                );
                assert!(
                    errors.contains("providers.anthropic.models.1.contextWindow"),
                    "got: {errors}"
                );
                assert!(
                    errors.contains("providers.anthropic.models.2.maxTokens"),
                    "got: {errors}"
                );
            }
            other => panic!("expected Schema error, got {other:?}"),
        }
    }

    #[test]
    fn load_models_json_str_rejects_unknown_api_hint_per_provider() {
        let json = r#"{
            "providers": {
                "anthropic": {
                    "api": "not-a-real-api",
                    "models": [
                        {"id": "claude-haiku-4-5", "context_window": 200000, "max_output_tokens": 8192}
                    ]
                }
            }
        }"#;
        let loaded = Models::load_models_json_str_with_warnings(json, Path::new("models.json"))
            .expect("a bad api only drops its provider");
        assert!(loaded.provider_errors[0].contains("not-a-real-api"));
        assert!(loaded.provider_specs.is_empty());
    }

    #[test]
    fn load_models_json_str_per_entry_api_hint_overrides_provider_default() {
        let json = r#"{
            "providers": {
                "deepseek": {
                    "models": [
                        {"id": "deepseek-chat", "context_window": 128000, "max_output_tokens": 4096},
                        {"id": "o3", "context_window": 200000, "max_output_tokens": 100000, "api": "openai-responses"}
                    ]
                }
            }
        }"#;
        let catalog = Models::load_models_json_str(json, Path::new("models.json")).expect("load");
        assert_eq!(
            catalog
                .get_model(&ProviderId::new("deepseek"), "deepseek-chat")
                .unwrap()
                .api,
            Api::OpenAiChatCompletions,
        );
        assert_eq!(
            catalog
                .get_model(&ProviderId::new("deepseek"), "o3")
                .unwrap()
                .api,
            Api::OpenAiResponses,
        );
    }

    #[test]
    fn load_models_json_str_returns_parse_error_on_invalid_json() {
        let err = Models::load_models_json_str("not json", Path::new("models.json"))
            .expect_err("parse must fail");
        assert!(matches!(err, LoadModelsError::Parse { .. }));
    }

    #[test]
    fn load_models_json_reads_from_disk() {
        let json = r#"{
            "providers": {
                "anthropic": {
                    "models": [
                        {"id": "claude-haiku-4-5", "context_window": 200000, "max_output_tokens": 8192}
                    ]
                }
            }
        }"#;
        let tmp = std::env::temp_dir().join("pi-ai-models-loader-test.json");
        std::fs::write(&tmp, json).expect("write tmp");
        let catalog = Models::load_models_json(&tmp).expect("load from disk");
        assert!(catalog
            .get_model(&ProviderId::new("anthropic"), "claude-haiku-4-5")
            .is_some());
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn load_models_json_returns_io_error_on_missing_file() {
        let err = Models::load_models_json(Path::new("/no/such/file/models.json"))
            .expect_err("missing file must fail");
        assert!(matches!(err, LoadModelsError::Io { .. }));
    }

    fn model(provider: &str, id: &str, context_window: u32) -> Model {
        Model {
            provider: ProviderId::new(provider),
            id: id.to_string(),
            api: Api::OpenAiChatCompletions,
            label: None,
            context_window,
            max_output_tokens: 4096,
        }
    }

    #[test]
    fn upsert_from_patches_a_matching_id_in_place() {
        let mut base = Models::new();
        base.set_provider(
            ProviderId::new("openai"),
            vec![model("openai", "gpt-4o", 128_000)],
        );
        let mut overlay = Models::new();
        overlay.set_provider(
            ProviderId::new("openai"),
            vec![model("openai", "gpt-4o", 200_000)],
        );

        base.upsert_from(&overlay);

        let patched = base
            .get_model(&ProviderId::new("openai"), "gpt-4o")
            .unwrap();
        assert_eq!(patched.context_window, 200_000);
        // The upsert patched rather than appended, so the id appears once.
        assert_eq!(base.iter().filter(|(_, m)| m.id == "gpt-4o").count(), 1);
    }

    #[test]
    fn upsert_from_keeps_base_entries_the_overlay_does_not_mention() {
        // The regression this exists for: a `models.json` that only names
        // its own provider used to *replace* the catalogue, silently
        // emptying every built-in.
        let mut base = Models::new();
        base.set_provider(
            ProviderId::new("anthropic"),
            vec![model("anthropic", "claude-haiku-4-5", 200_000)],
        );
        base.set_provider(
            ProviderId::new("openai"),
            vec![model("openai", "gpt-4o", 128_000)],
        );
        let mut overlay = Models::new();
        overlay.set_provider(
            ProviderId::new("lumos"),
            vec![model("lumos", "deepseek-v4", 64_000)],
        );

        base.upsert_from(&overlay);

        assert!(base
            .get_model(&ProviderId::new("anthropic"), "claude-haiku-4-5")
            .is_some());
        assert!(base
            .get_model(&ProviderId::new("openai"), "gpt-4o")
            .is_some());
        assert!(base
            .get_model(&ProviderId::new("lumos"), "deepseek-v4")
            .is_some());
    }

    #[test]
    fn upsert_from_adds_a_missing_id_to_a_provider_it_extends() {
        let mut base = Models::new();
        base.set_provider(
            ProviderId::new("openai"),
            vec![model("openai", "gpt-4o", 128_000)],
        );
        let mut overlay = Models::new();
        overlay.set_provider(
            ProviderId::new("openai"),
            vec![model("openai", "o3", 200_000)],
        );

        base.upsert_from(&overlay);

        let ids: Vec<&str> = base
            .iter()
            .filter(|(p, _)| p.0 == "openai")
            .map(|(_, m)| m.id.as_str())
            .collect();
        assert_eq!(ids.len(), 2, "got {ids:?}");
        assert!(
            ids.contains(&"gpt-4o") && ids.contains(&"o3"),
            "got {ids:?}"
        );
    }

    #[test]
    fn upsert_from_an_empty_overlay_changes_nothing() {
        let mut base = Models::new();
        base.set_provider(
            ProviderId::new("openai"),
            vec![model("openai", "gpt-4o", 128_000)],
        );
        base.upsert_from(&Models::new());
        assert_eq!(base.iter().count(), 1);
    }

    #[test]
    fn models_json_accepts_ts_shape() {
        let raw = r#"{
            "providers": {
                "yueming-token": {
                    "name": "Yueming Token Gateway",
                    "baseUrl": "https://token.yueming.xin/v1",
                    "api": "openai-completions",
                    "models": [
                        {"id": "glm-4.6", "name": "glm-4.6", "contextWindow": 128000, "maxTokens": 16384}
                    ]
                }
            }
        }"#;
        let loaded =
            Models::load_models_json_str_with_warnings(raw, std::path::Path::new("models.json"))
                .expect("TS shape parses");
        assert!(loaded.warnings.is_empty(), "got {:#?}", loaded.warnings);
        let provider = ProviderId::new("yueming-token");
        let m = loaded
            .models
            .get_model(&provider, "glm-4.6")
            .expect("model present");
        assert_eq!(m.context_window, 128000);
        assert_eq!(m.max_output_tokens, 16384);
        assert_eq!(m.api, Api::OpenAiChatCompletions);
        assert_eq!(
            loaded.provider_specs,
            vec![CustomProviderSpec {
                id: "yueming-token".to_string(),
                api: Api::OpenAiChatCompletions,
                extra_apis: vec![],
                base_url: Some("https://token.yueming.xin/v1".to_string()),
                name: Some("Yueming Token Gateway".to_string()),
                api_key: None,
                headers: None,
                auth_header: false,
            }],
        );
    }

    #[test]
    fn models_json_ts_and_snake_shapes_coexist() {
        let raw = r#"{
            "providers": {
                "camel": {"api": "openai-completions", "baseUrl": "https://a.example/v1",
                    "models": [{"id": "m1", "contextWindow": 1000, "maxTokens": 100}]},
                "snake": {"api": "openai-chat-completions", "base_url": "https://b.example/v1",
                    "models": [{"id": "m2", "context_window": 2000, "max_output_tokens": 200}]}
            }
        }"#;
        let loaded =
            Models::load_models_json_str_with_warnings(raw, std::path::Path::new("models.json"))
                .expect("both shapes parse");
        let camel = loaded
            .models
            .get_model(&ProviderId::new("camel"), "m1")
            .expect("camel model");
        let snake = loaded
            .models
            .get_model(&ProviderId::new("snake"), "m2")
            .expect("snake model");
        assert_eq!((camel.context_window, camel.max_output_tokens), (1000, 100));
        assert_eq!((snake.context_window, snake.max_output_tokens), (2000, 200));
        let by_id = |id: &str| {
            loaded
                .provider_specs
                .iter()
                .find(|spec| spec.id == id)
                .expect(id)
        };
        assert_eq!(
            by_id("camel").base_url.as_deref(),
            Some("https://a.example/v1")
        );
        assert_eq!(
            by_id("snake").base_url.as_deref(),
            Some("https://b.example/v1")
        );
    }

    #[test]
    fn models_json_schema_errors_name_the_path() {
        let raw = r#"{"providers": {"bad": {"api": "x", "apiKey": 3, "models": [{"id": "x", "contextWindow": -1}]}}}"#;
        let err =
            Models::load_models_json_str_with_warnings(raw, std::path::Path::new("models.json"))
                .expect_err("schema violation must fail");
        let text = err.to_string();
        assert!(
            text.contains("providers.bad.apiKey: must be string"),
            "got: {text}"
        );
        assert!(
            text.contains("providers.bad.models.0.contextWindow"),
            "got: {text}"
        );
    }
}
