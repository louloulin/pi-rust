//! Reader for `~/.pi/agent/models-store.json`, the *discovered* provider
//! catalogs the TypeScript build writes after it checks a provider's
//! remote model list (upstream `FileModelsStore`).
//!
//! This is not the same file as the one [`crate::models_store`] reads:
//! that module caches a whole fetched [`crate::models::Models`] in
//! `models-cache.json`, while `models-store.json` holds one entry *per
//! provider* whose `models` array is an upstream `Model[]` — each with its
//! own `baseUrl`, `api` family, `reasoning` flag and pricing. Providers
//! that exist only in that file (a user's gateway, a subscription proxy)
//! are otherwise invisible to this build, so reading it is what makes
//! `--model lumos/<id>` resolvable without a hand-written `models.json`.
//!
//! The loader is deliberately lenient: a provider or entry this build
//! cannot use is reported as a warning and skipped, never allowed to
//! invalidate the rest of the file. That is the same tolerance the
//! upstream reader has (it `JSON.parse`s and indexes by key), and it is
//! the opposite of the `models.json` behaviour a typo must trip.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::Path;
use std::sync::{OnceLock, RwLock};

use pi_protocol::{Api, Model, ProviderId};
use serde::Deserialize;

/// One provider's discovered catalog (`models-store.json` value).
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveredCatalog {
    /// Provider id — the key this catalog was stored under.
    pub provider_id: String,
    /// The catalog's model entries, in file order.
    pub models: Vec<DiscoveredModel>,
    /// Unix timestamp of the last completed remote check.
    pub checked_at: Option<i64>,
    /// Opaque ETag from the remote catalog, stored verbatim.
    pub etag: Option<String>,
    /// Unix timestamp from the remote catalog's `Last-Modified`.
    pub last_modified: Option<i64>,
}

/// One entry of a discovered catalog — the upstream `Model` fields this
/// build has a use for.
///
/// `base_url` and `api` are per *entry* because that is how the file
/// stores them; in practice every entry of a provider repeats the same
/// pair. [`DiscoveredCatalog::transport`] collapses that to the one
/// provider-level pair the router registers an adapter with.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DiscoveredModel {
    /// The model's id as the provider names it on the wire.
    pub id: String,
    /// Human-readable label, when the catalog carries one.
    pub name: Option<String>,
    /// Endpoint this entry is served from, when the file names one.
    pub base_url: Option<String>,
    /// Wire name of the API family, e.g. `openai-completions`.
    pub api: Option<String>,
    /// Whether the model emits reasoning/thinking output.
    pub reasoning: bool,
    /// Prompt context limit in tokens, when known.
    pub context_window: Option<u32>,
    /// Completion output limit in tokens, when known.
    pub max_output_tokens: Option<u32>,
    /// Per-million-token pricing, when the catalog records it.
    pub cost: Option<DiscoveredCost>,
    /// Maps pi thinking levels to provider-specific values; a `null`
    /// value marks that level unsupported for this model.
    pub thinking_level_map: Option<BTreeMap<String, Option<String>>>,
    /// Input modalities the model accepts (`text`, `image`).
    pub input: Vec<String>,
    /// Extra HTTP headers every request to this model carries.
    pub headers: BTreeMap<String, String>,
}

/// Per-million-token pricing in USD, exactly as the file records it.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DiscoveredCost {
    /// Price per million input (prompt) tokens.
    pub input: f64,
    /// Price per million output (completion) tokens.
    pub output: f64,
    /// Price per million tokens read from the prompt cache.
    pub cache_read: f64,
    /// Price per million tokens written to the prompt cache.
    pub cache_write: f64,
}

impl DiscoveredCatalog {
    /// The single `(api, base_url)` pair every entry of this catalog
    /// agrees on, or `None` when the entries disagree or none carries one.
    ///
    /// Prefer [`transports`](Self::transports) when registering: a
    /// catalog is allowed to span more than one wire protocol, and this
    /// accessor answers `None` for exactly those.
    pub fn transport(&self) -> Option<(Api, String)> {
        let mut pairs = self.transports();
        match pairs.len() {
            1 => pairs.pop(),
            _ => None,
        }
    }

    /// Every distinct `(api, base_url)` pair the entries name, in file
    /// order.
    ///
    /// Upstream stores `api` per *model*, not per provider, so one
    /// catalog can legitimately mix protocols: the user's `opencode-go`
    /// serves 24 models over `openai-completions`, 6 over
    /// `openai-responses` and 2 over `anthropic-messages`. Collapsing
    /// that to one pair would leave two thirds of the catalog with an
    /// adapter that speaks the wrong protocol, so registration walks this
    /// list instead.
    pub fn transports(&self) -> Vec<(Api, String)> {
        let mut pairs: Vec<(Api, String)> = Vec::new();
        for entry in &self.models {
            let (Some(api), Some(base_url)) = (
                entry.api.as_deref().and_then(api_from_wire_name),
                entry
                    .base_url
                    .as_deref()
                    .filter(|url| !url.trim().is_empty()),
            ) else {
                continue;
            };
            let pair = (api, base_url.to_string());
            if !pairs.contains(&pair) {
                pairs.push(pair);
            }
        }
        pairs
    }

    /// This catalog's entries as catalog [`Model`]s for `provider_id`.
    pub fn to_models(&self, provider_id: &ProviderId) -> Vec<Model> {
        self.models
            .iter()
            .map(|entry| entry.to_model(provider_id))
            .collect()
    }
}

impl DiscoveredModel {
    /// The reduced catalog entry this build's `Models` stores.
    ///
    /// Fields the file carries but [`Model`] has no place for (`cost`,
    /// `reasoning`, `thinking_level_map`, …) are not lost — they stay on
    /// the [`DiscoveredModel`] and are queried from there.
    pub fn to_model(&self, provider_id: &ProviderId) -> Model {
        Model {
            provider: provider_id.clone(),
            id: self.id.clone(),
            api: self
                .api
                .as_deref()
                .and_then(api_from_wire_name)
                .unwrap_or(Api::OpenAiChatCompletions),
            label: self.name.clone(),
            context_window: self.context_window.unwrap_or(0),
            max_output_tokens: self.max_output_tokens.unwrap_or(0),
        }
    }
}

/// Map a `models-store.json` / `models.json` API name to an [`Api`].
///
/// Accepts the upstream spellings (`openai-completions`, the name the
/// discovered catalogs actually use) as well as this build's earlier
/// `openai-chat-completions` alias, so both files share one mapping.
pub fn api_from_wire_name(name: &str) -> Option<Api> {
    match name {
        "anthropic-messages" => Some(Api::AnthropicMessages),
        "openai-completions" | "openai-chat-completions" => Some(Api::OpenAiChatCompletions),
        "openai-responses" => Some(Api::OpenAiResponses),
        "azure-openai-responses" => Some(Api::AzureOpenAiResponses),
        "google-generative-ai" => Some(Api::GoogleGenerativeAi),
        "bedrock-converse" | "bedrock-converse-stream" => Some(Api::BedrockConverse),
        "cohere-v2" => Some(Api::CohereV2),
        "google-vertex" => Some(Api::GoogleVertex),
        "openai-codex-responses" => Some(Api::OpenAiCodexResponses),
        "pi-messages" => Some(Api::PiMessages),
        "mistral-conversations" => Some(Api::MistralConversations),
        "faux" => Some(Api::Faux),
        _ => None,
    }
}

/// Process-wide `(provider, model id) -> reasoning` overlay built from the
/// discovered catalogs.
///
/// [`pi_protocol::Model`] carries no `reasoning` field — it has hundreds of
/// literal construction sites — so the flag would otherwise be lost on the
/// way from this reader to the thinking layer. Recording it once at startup
/// keeps the query a plain lookup, with no plumb-through at every call site.
static DISCOVERED_REASONING: OnceLock<RwLock<HashMap<(String, String), bool>>> = OnceLock::new();

fn reasoning_table() -> &'static RwLock<HashMap<(String, String), bool>> {
    DISCOVERED_REASONING.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Record the `reasoning` flags of the given catalogs.
///
/// Called once at startup with the catalogs that were merged into the model
/// catalogue; recording the same catalog twice is idempotent.
pub fn record_discovered_reasoning(catalogs: &[DiscoveredCatalog]) {
    let Ok(mut table) = reasoning_table().write() else {
        // A poisoned lock means a previous reader panicked mid-lookup. The
        // flags are a display hint, so losing them is not worth a panic.
        return;
    };
    for catalog in catalogs {
        for model in &catalog.models {
            table.insert(
                (catalog.provider_id.clone(), model.id.clone()),
                model.reasoning,
            );
            // Request builders read capabilities from `model_meta`; a
            // discovered entry overrides (and is merged over) the catalog.
            let thinking_level_map =
                model
                    .thinking_level_map
                    .as_ref()
                    .map(|map| {
                        crate::model_meta::ThinkingLevelMap::from_pairs(map.iter().filter_map(
                            |(level, value)| Some((level.parse().ok()?, value.as_deref())),
                        ))
                    })
                    .unwrap_or_default();
            crate::model_meta::register_model_meta(
                &catalog.provider_id,
                &model.id,
                crate::model_meta::ModelMeta {
                    reasoning: Some(model.reasoning),
                    input_image: (!model.input.is_empty())
                        .then(|| model.input.iter().any(|kind| kind == "image")),
                    thinking_level_map,
                    compat: serde_json::Map::new(),
                    ..Default::default()
                },
            );
        }
    }
}

/// The discovered `reasoning` flag for `(provider, model_id)`, if the
/// startup merge saw one.
pub fn discovered_reasoning(provider: &str, model_id: &str) -> Option<bool> {
    let table = reasoning_table().read().ok()?;
    table
        .get(&(provider.to_string(), model_id.to_string()))
        .copied()
}

/// A catalog this build cannot use, kept so the caller can say *why*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedCatalog {
    /// The provider the unusable catalog was stored under.
    pub provider_id: String,
    /// Human-readable explanation of why the catalog was skipped.
    pub reason: String,
}

/// Outcome of reading `models-store.json`.
#[derive(Debug, Clone, Default)]
pub struct DiscoveredCatalogs {
    /// Every usable catalog, keyed by provider id.
    pub catalogs: Vec<DiscoveredCatalog>,
    /// Providers parsed but skipped, each with the reason. Advisory only.
    pub skipped: Vec<SkippedCatalog>,
}

/// Why `models-store.json` could not be read at all.
///
/// A missing file is *not* an error — most users never discover a provider
/// — so it yields an empty result instead.
#[derive(Debug)]
pub enum LoadDiscoveredError {
    /// Reading `models-store.json` failed (permissions, I/O error).
    Io(std::io::Error),
    /// The file exists but is not valid JSON of the expected shape.
    Parse(serde_json::Error),
}

impl fmt::Display for LoadDiscoveredError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "reading the models store failed: {error}"),
            Self::Parse(error) => write!(formatter, "parsing the models store failed: {error}"),
        }
    }
}

impl std::error::Error for LoadDiscoveredError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Parse(error) => Some(error),
        }
    }
}

/// Read the discovered catalogs from `path`.
///
/// A missing file yields an empty result (no providers were ever
/// discovered); a malformed one is an error, because a truncated or
/// half-written file means the cache cannot be trusted at all.
pub fn load_discovered_catalogs(path: &Path) -> Result<DiscoveredCatalogs, LoadDiscoveredError> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DiscoveredCatalogs::default());
        }
        Err(error) => return Err(LoadDiscoveredError::Io(error)),
    };
    parse_discovered_catalogs(raw.strip_prefix('\u{feff}').unwrap_or(&raw))
}

/// Parse the store's JSON body (see [`load_discovered_catalogs`]).
pub fn parse_discovered_catalogs(raw: &str) -> Result<DiscoveredCatalogs, LoadDiscoveredError> {
    let stored: BTreeMap<String, StoredEntry> =
        serde_json::from_str(raw).map_err(LoadDiscoveredError::Parse)?;

    let mut result = DiscoveredCatalogs::default();
    for (provider_id, entry) in stored {
        let mut models = Vec::with_capacity(entry.models.len());
        let mut unusable = 0usize;
        for model in entry.models {
            // Image and classifier rows share the store with chat models; they are
            // not catalog `Model`s of this build.
            if model.kind.as_deref().is_some_and(|kind| kind != "chat") {
                continue;
            }
            if model.id.trim().is_empty() {
                unusable += 1;
                continue;
            }
            // A model whose api this build has no adapter for is not
            // usable, but its siblings are — count it and carry on.
            if let Some(api) = model.api.as_deref() {
                if api_from_wire_name(api).is_none() {
                    unusable += 1;
                    continue;
                }
            }
            models.push(model.into_discovered());
        }
        if models.is_empty() {
            result.skipped.push(SkippedCatalog {
                provider_id,
                reason: if unusable > 0 {
                    format!("no usable model entry ({unusable} skipped)")
                } else {
                    "catalog is empty".to_string()
                },
            });
            continue;
        }
        if unusable > 0 {
            result.skipped.push(SkippedCatalog {
                provider_id: provider_id.clone(),
                reason: format!("{unusable} model entry/entries skipped"),
            });
        }
        result.catalogs.push(DiscoveredCatalog {
            provider_id,
            models,
            checked_at: entry.checked_at,
            etag: entry.etag,
            last_modified: entry.last_modified,
        });
    }
    Ok(result)
}

/// The file's per-provider value, with only the fields this build reads.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredEntry {
    #[serde(default)]
    models: Vec<StoredModel>,
    #[serde(default)]
    checked_at: Option<i64>,
    #[serde(default)]
    etag: Option<String>,
    #[serde(default)]
    last_modified: Option<i64>,
}

/// One upstream `Model` record. Unknown keys are ignored on purpose: the
/// store is written by another build and may carry fields this one has no
/// opinion about.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredModel {
    id: String,
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    api: Option<String>,
    #[serde(default)]
    reasoning: bool,
    #[serde(default)]
    context_window: Option<u32>,
    #[serde(default)]
    max_tokens: Option<u32>,
    #[serde(default)]
    cost: Option<StoredCost>,
    #[serde(default)]
    thinking_level_map: Option<BTreeMap<String, Option<String>>>,
    #[serde(default)]
    input: Vec<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

impl StoredModel {
    fn into_discovered(self) -> DiscoveredModel {
        DiscoveredModel {
            id: self.id,
            name: self.name,
            base_url: self.base_url,
            api: self.api,
            reasoning: self.reasoning,
            context_window: self.context_window,
            max_output_tokens: self.max_tokens,
            cost: self.cost.map(StoredCost::into_discovered),
            thinking_level_map: self.thinking_level_map,
            input: self.input,
            headers: self.headers,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredCost {
    #[serde(default)]
    input: f64,
    #[serde(default)]
    output: f64,
    #[serde(default)]
    cache_read: f64,
    #[serde(default)]
    cache_write: f64,
}

impl StoredCost {
    fn into_discovered(self) -> DiscoveredCost {
        DiscoveredCost {
            input: self.input,
            output: self.output,
            cache_read: self.cache_read,
            cache_write: self.cache_write,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A trimmed copy of a real `models-store.json`: two providers, one of
    /// them carrying the fields the plan turns on (`baseUrl`, `api`,
    /// `reasoning`, `cost`, `thinkingLevelMap`).
    const FIXTURE: &str = r#"{
        "lumos": {
            "checkedAt": 1758000000,
            "models": [
                {
                    "id": "deepseek-v4.1-flash",
                    "name": "deepseek-v4.1-flash",
                    "provider": "lumos",
                    "baseUrl": "https://sub.example.xyz/v1",
                    "api": "openai-completions",
                    "reasoning": true,
                    "input": ["text"],
                    "cost": {"input": 0.14, "output": 0.28, "cacheRead": 0.0028, "cacheWrite": 0.14},
                    "contextWindow": 1000000,
                    "maxTokens": 16384,
                    "thinkingLevelMap": {"off": "none", "minimal": null, "low": "low"}
                }
            ]
        },
        "minimax-cn": {
            "checkedAt": 1758000000,
            "etag": "W/\"abc\"",
            "lastModified": 1757000000,
            "models": [
                {
                    "id": "MiniMax-M2.7",
                    "name": "MiniMax M2.7",
                    "baseUrl": "https://api.minimaxi.com/anthropic",
                    "api": "anthropic-messages",
                    "reasoning": true,
                    "contextWindow": 204800,
                    "maxTokens": 32768
                }
            ]
        }
    }"#;

    fn catalogs() -> DiscoveredCatalogs {
        parse_discovered_catalogs(FIXTURE).expect("the fixture must parse")
    }

    #[test]
    fn reads_the_discovered_fields_the_plan_turns_on() {
        let result = catalogs();
        assert!(result.skipped.is_empty(), "skipped: {:?}", result.skipped);
        let lumos = result
            .catalogs
            .iter()
            .find(|catalog| catalog.provider_id == "lumos")
            .expect("lumos must be present");

        assert_eq!(lumos.checked_at, Some(1_758_000_000));
        assert_eq!(lumos.models.len(), 1);
        let model = &lumos.models[0];
        assert_eq!(model.id, "deepseek-v4.1-flash");
        assert!(model.reasoning);
        assert_eq!(model.context_window, Some(1_000_000));
        assert_eq!(model.max_output_tokens, Some(16_384));
        assert_eq!(
            model.base_url.as_deref(),
            Some("https://sub.example.xyz/v1")
        );
        assert_eq!(model.api.as_deref(), Some("openai-completions"));
        assert_eq!(
            model.cost,
            Some(DiscoveredCost {
                input: 0.14,
                output: 0.28,
                cache_read: 0.0028,
                cache_write: 0.14,
            })
        );
        let levels = model.thinking_level_map.as_ref().expect("levels");
        assert_eq!(levels.get("off").and_then(Option::as_deref), Some("none"));
        assert_eq!(levels.get("minimal"), Some(&None));
    }

    #[test]
    fn maps_the_upstream_api_names() {
        // The discovered catalogs spell chat-completions without the
        // `chat-` infix this build's `models.json` uses.
        assert_eq!(
            api_from_wire_name("openai-completions"),
            Some(Api::OpenAiChatCompletions)
        );
        assert_eq!(
            api_from_wire_name("openai-chat-completions"),
            Some(Api::OpenAiChatCompletions)
        );
        assert_eq!(
            api_from_wire_name("anthropic-messages"),
            Some(Api::AnthropicMessages)
        );
        assert_eq!(
            api_from_wire_name("openai-responses"),
            Some(Api::OpenAiResponses)
        );
        assert_eq!(api_from_wire_name("not-an-api"), None);
    }

    #[test]
    fn collapses_a_uniform_catalog_to_one_transport() {
        let result = catalogs();
        let lumos = &result.catalogs[0];
        assert_eq!(
            lumos.transport(),
            Some((
                Api::OpenAiChatCompletions,
                "https://sub.example.xyz/v1".to_string()
            ))
        );
        // One pair means one adapter to register, so the two views agree.
        assert_eq!(
            lumos.transports(),
            vec![(
                Api::OpenAiChatCompletions,
                "https://sub.example.xyz/v1".to_string()
            )]
        );
    }

    #[test]
    fn a_catalog_whose_entries_disagree_has_no_single_transport() {
        // A split catalog has no *single* endpoint to collapse to, but it is
        // not unusable: each pair names an adapter, and registering all of
        // them is what keeps the second protocol's models streamable rather
        // than silently dropped.
        let catalog = DiscoveredCatalog {
            provider_id: "split".into(),
            checked_at: None,
            etag: None,
            last_modified: None,
            models: vec![
                DiscoveredModel {
                    id: "a".into(),
                    base_url: Some("https://one.example/v1".into()),
                    api: Some("openai-completions".into()),
                    ..DiscoveredModel::default()
                },
                DiscoveredModel {
                    id: "b".into(),
                    base_url: Some("https://two.example/v1".into()),
                    api: Some("openai-completions".into()),
                    ..DiscoveredModel::default()
                },
            ],
        };
        assert_eq!(catalog.transport(), None);
        assert_eq!(
            catalog.transports(),
            vec![
                (
                    Api::OpenAiChatCompletions,
                    "https://one.example/v1".to_string()
                ),
                (
                    Api::OpenAiChatCompletions,
                    "https://two.example/v1".to_string()
                ),
            ]
        );
    }

    #[test]
    fn entries_without_a_transport_are_skipped_when_collapsing() {
        let catalog = DiscoveredCatalog {
            provider_id: "partial".into(),
            checked_at: None,
            etag: None,
            last_modified: None,
            models: vec![
                DiscoveredModel {
                    id: "no-endpoint".into(),
                    ..DiscoveredModel::default()
                },
                DiscoveredModel {
                    id: "usable".into(),
                    base_url: Some("https://one.example/v1".into()),
                    api: Some("openai-completions".into()),
                    ..DiscoveredModel::default()
                },
            ],
        };
        assert_eq!(
            catalog.transport(),
            Some((
                Api::OpenAiChatCompletions,
                "https://one.example/v1".to_string()
            ))
        );
    }

    #[test]
    fn to_models_projects_the_catalog_entries() {
        let result = catalogs();
        let minimax = result
            .catalogs
            .iter()
            .find(|catalog| catalog.provider_id == "minimax-cn")
            .expect("minimax-cn must be present");
        let models = minimax.to_models(&ProviderId::new("minimax-cn"));

        assert_eq!(models.len(), 1);
        assert_eq!(
            models[0],
            Model {
                provider: ProviderId::new("minimax-cn"),
                id: "MiniMax-M2.7".into(),
                api: Api::AnthropicMessages,
                label: Some("MiniMax M2.7".into()),
                context_window: 204_800,
                max_output_tokens: 32_768,
            }
        );
    }

    #[test]
    fn an_unusable_api_name_skips_only_that_entry() {
        let raw = r#"{
            "mixed": {
                "models": [
                    {"id": "good", "api": "openai-completions", "baseUrl": "https://x/v1"},
                    {"id": "alien", "api": "quantum-telepathy", "baseUrl": "https://x/v1"}
                ]
            }
        }"#;
        let result = parse_discovered_catalogs(raw).expect("must parse");
        assert_eq!(result.catalogs.len(), 1);
        assert_eq!(result.catalogs[0].models.len(), 1);
        assert_eq!(result.catalogs[0].models[0].id, "good");
        assert_eq!(result.skipped.len(), 1);
        assert!(result.skipped[0].reason.contains("skipped"));
    }

    #[test]
    fn a_catalog_with_no_usable_entry_is_skipped_not_fatal() {
        let raw = r#"{
            "empty": {"models": []},
            "alien": {"models": [{"id": "x", "api": "quantum-telepathy"}]},
            "usable": {"models": [{"id": "y", "api": "openai-completions", "baseUrl": "https://x/v1"}]}
        }"#;
        let result = parse_discovered_catalogs(raw).expect("must parse");
        assert_eq!(result.catalogs.len(), 1);
        assert_eq!(result.catalogs[0].provider_id, "usable");
        assert_eq!(result.skipped.len(), 2);
    }

    #[test]
    fn unknown_fields_do_not_break_the_read() {
        // The store is written by another build; a field this one has no
        // opinion about must not invalidate the catalog.
        let raw = r#"{
            "p": {
                "models": [{"id": "m", "api": "openai-completions", "baseUrl": "https://x/v1", "future": {"a": 1}}],
                "futureTopLevel": true
            }
        }"#;
        let result = parse_discovered_catalogs(raw).expect("must parse");
        assert_eq!(result.catalogs.len(), 1);
        assert_eq!(result.catalogs[0].models[0].id, "m");
    }

    #[test]
    fn a_catalog_without_an_api_hint_keeps_its_entries() {
        // `api` is optional in the file; the entry then falls back to the
        // chat-completions family when projected, rather than vanishing.
        let raw = r#"{"p": {"models": [{"id": "m", "baseUrl": "https://x/v1"}]}}"#;
        let result = parse_discovered_catalogs(raw).expect("must parse");
        let models = result.catalogs[0].to_models(&ProviderId::new("p"));
        assert_eq!(models[0].api, Api::OpenAiChatCompletions);
    }

    #[test]
    fn a_missing_file_is_an_empty_result_not_an_error() {
        let path = std::env::temp_dir().join("pi-discovered-absent-fixture.json");
        let _ = std::fs::remove_file(&path);
        let result = load_discovered_catalogs(&path).expect("a missing store is not an error");
        assert!(result.catalogs.is_empty());
    }

    #[test]
    fn a_malformed_file_is_an_error() {
        let path = std::env::temp_dir().join(format!(
            "pi-discovered-truncated-{}.json",
            std::process::id()
        ));
        std::fs::write(&path, r#"{"lumos": {"models": [{"id":"x""#).expect("write fixture");
        let error =
            load_discovered_catalogs(&path).expect_err("a truncated store must be reported");
        assert!(matches!(error, LoadDiscoveredError::Parse(_)));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_recorded_reasoning_flag_is_queryable_by_provider_and_id() {
        // The table is process-wide and the test binary runs tests in
        // parallel, so this fixture uses provider ids no other test names.
        let json = r#"{
            "reasoning-overlay-test": {
                "models": [
                    {"id": "thinker", "api": "openai-completions", "baseUrl": "https://x/v1", "reasoning": true},
                    {"id": "plain", "api": "openai-completions", "baseUrl": "https://x/v1", "reasoning": false}
                ]
            }
        }"#;
        let parsed = parse_discovered_catalogs(json).expect("parse");
        record_discovered_reasoning(&parsed.catalogs);

        assert_eq!(
            discovered_reasoning("reasoning-overlay-test", "thinker"),
            Some(true)
        );
        assert_eq!(
            discovered_reasoning("reasoning-overlay-test", "plain"),
            Some(false)
        );
        // An id the merge never saw must stay unknown, so the caller keeps
        // its heuristic rather than reading a default.
        assert_eq!(
            discovered_reasoning("reasoning-overlay-test", "never-seen"),
            None
        );
        assert_eq!(discovered_reasoning("no-such-provider", "thinker"), None);
    }

    #[test]
    fn recording_an_empty_catalog_set_is_a_no_op() {
        record_discovered_reasoning(&[]);
        assert_eq!(discovered_reasoning("empty-overlay-test", "anything"), None);
    }

    #[test]
    fn reads_a_file_and_strips_a_bom() {
        let path =
            std::env::temp_dir().join(format!("pi-discovered-bom-{}.json", std::process::id()));
        std::fs::write(
            &path,
            format!(
                "\u{feff}{}",
                r#"{"p": {"models": [{"id": "m", "api": "openai-completions", "baseUrl": "https://x/v1"}]}}"#
            ),
        )
        .expect("write fixture");
        let result = load_discovered_catalogs(&path).expect("a BOM must not break the read");
        assert_eq!(result.catalogs.len(), 1);
        let _ = std::fs::remove_file(&path);
    }
}
