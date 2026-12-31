//! Provider stubs. Stage 1 replaces these with real streaming adapters.

pub mod anthropic;
pub mod azure_openai_responses;
pub mod bedrock_converse;
pub mod cohere_v2;
pub mod discovered;
pub mod faux;
pub(crate) mod generated_catalog;
pub mod github_copilot_headers;
pub mod google;
pub mod google_vertex;
pub mod mistral;
pub mod openai;
pub mod openai_codex_responses;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod openai_codex_ws;
pub mod openai_compat;
pub mod openai_responses;
pub mod pi_messages;
pub mod registry;

pub use azure_openai_responses::{
    parse_deployment_name_map, AzureOpenAiResponsesProvider, DEFAULT_API_VERSION,
};
pub use bedrock_converse::{
    BedrockConverseProvider, BedrockCredentials, EMPTY_TEXT_PLACEHOLDER, SIGNING_SERVICE,
};
pub use cohere_v2::CohereV2Provider;
pub use discovered::{
    api_from_wire_name, discovered_reasoning, load_discovered_catalogs,
    record_discovered_reasoning, DiscoveredCatalog, DiscoveredCatalogs, DiscoveredCost,
    DiscoveredModel, LoadDiscoveredError, SkippedCatalog,
};
pub use registry::{find_provider, ProviderSpec, BUILTIN_PROVIDERS};

/// The `Model.reasoning` flag for `(provider, model_id)`.
///
/// Consults the built-in catalog first — it is curated, so it wins — then the
/// catalogs discovered from `models-store.json`. `None` means neither
/// recorded one, and the caller falls back to its id heuristic (see
/// `pi-coding-agent`'s `thinking::model_supports_thinking`).
pub fn model_reasoning(provider: &str, model_id: &str) -> Option<bool> {
    registry::model_reasoning(provider, model_id)
        .or_else(|| discovered_reasoning(provider, model_id))
}
