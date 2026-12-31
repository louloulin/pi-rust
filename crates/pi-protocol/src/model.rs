//! Model descriptor + provider identifier. Mirrors `packages/ai/src/types.ts`.

use serde::{Deserialize, Serialize};

/// Provider identifier — matches the keys in the model catalog.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProviderId(pub String);

impl ProviderId {
    /// Convenience constructor.
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
}

impl std::fmt::Display for ProviderId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// API family — drives provider-specific stream adapters in `pi-ai`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Api {
    /// OpenAI chat completions.
    OpenAiChatCompletions,
    /// OpenAI Responses.
    OpenAiResponses,
    /// Azure OpenAI Responses — the deployment-scoped variant of
    /// [`Api::OpenAiResponses`] (`POST /deployments/{name}/responses`,
    /// `api-key` header). Mirrors the upstream `azure-openai-responses`
    /// API family.
    #[serde(rename = "azure-openai-responses")]
    AzureOpenAiResponses,
    /// Anthropic Messages.
    AnthropicMessages,
    /// Google Generative AI.
    GoogleGenerativeAi,
    /// Bedrock Converse / ConverseStream. Upstream spells the family
    /// `bedrock-converse-stream`; the old Rust spelling is still read.
    #[serde(rename = "bedrock-converse-stream", alias = "bedrock_converse")]
    BedrockConverse,
    /// Cohere v2.
    CohereV2,
    /// Google Vertex AI — the `@google/genai` Vertex client
    /// (`https://{location}-aiplatform.googleapis.com`), which differs from
    /// [`Api::GoogleGenerativeAi`] in host, auth and request shaping.
    /// Registered so the upstream catalog is representable; this build has
    /// no adapter for it yet (see `build_adapter`).
    #[serde(rename = "google-vertex")]
    GoogleVertex,
    /// OpenAI Codex Responses — the ChatGPT-backend Responses dialect
    /// (`https://chatgpt.com/backend-api`). Same story as
    /// [`Api::GoogleVertex`]: catalogued, not yet adapted.
    #[serde(rename = "openai-codex-responses")]
    OpenAiCodexResponses,
    /// pi-messages — pi's own message protocol, spoken by the Radius
    /// gateway: one `POST {baseUrl}/messages` carrying `{model, context,
    /// options}`, answered by an SSE stream of serialized assistant-message
    /// events.
    #[serde(rename = "pi-messages")]
    PiMessages,
    /// Mistral native Chat Completions.
    MistralConversations,
    /// Stub used by the faux provider in tests.
    Faux,
}

impl Api {
    /// Extension-facing wire id for this family.
    ///
    /// These strings are the ids upstream's TS `Api` union uses and that the
    /// `@earendil-works/pi-ai/compat` registry hands across the QuickJS
    /// boundary — **not** the `snake_case` spelling the `Serialize` impl
    /// produces. [`Api::from_api_id`] is the inverse; the two are the single
    /// source of truth for the mapping (host runners and the extension bridge
    /// both go through them, so they cannot drift apart).
    pub const fn api_id(self) -> &'static str {
        match self {
            Api::AnthropicMessages => "anthropic-messages",
            Api::OpenAiResponses => "openai-responses",
            Api::OpenAiChatCompletions => "openai-completions",
            Api::GoogleGenerativeAi => "google-generative-ai",
            Api::AzureOpenAiResponses => "azure-openai-responses",
            Api::BedrockConverse => "bedrock-converse-stream",
            Api::CohereV2 => "cohere-v2",
            Api::GoogleVertex => "google-vertex",
            Api::OpenAiCodexResponses => "openai-codex-responses",
            Api::PiMessages => "pi-messages",
            Api::MistralConversations => "mistral-conversations",
            Api::Faux => "faux",
        }
    }

    /// Parse an extension-facing wire id back into an [`Api`].
    ///
    /// Inverse of [`Api::api_id`]. Returns `None` for an unknown id so the
    /// caller can decide whether the family is merely unbridged or genuinely
    /// unknown; callers that only accept a subset (the shim bridge) filter
    /// with their own allow-list on top.
    pub fn from_api_id(id: &str) -> Option<Self> {
        Some(match id {
            "anthropic-messages" => Api::AnthropicMessages,
            "openai-responses" => Api::OpenAiResponses,
            "openai-completions" => Api::OpenAiChatCompletions,
            "google-generative-ai" => Api::GoogleGenerativeAi,
            "azure-openai-responses" => Api::AzureOpenAiResponses,
            "bedrock-converse-stream" => Api::BedrockConverse,
            "cohere-v2" => Api::CohereV2,
            "mistral-conversations" => Api::MistralConversations,
            "google-vertex" => Api::GoogleVertex,
            "openai-codex-responses" => Api::OpenAiCodexResponses,
            "pi-messages" => Api::PiMessages,
            "faux" => Api::Faux,
            _ => return None,
        })
    }
}

/// A registered model entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Model {
    /// Provider identifier.
    pub provider: ProviderId,
    /// Model identifier used in API requests.
    pub id: String,
    /// API family.
    pub api: Api,
    /// Human-readable label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Context window size in tokens.
    #[serde(default)]
    pub context_window: u32,
    /// Maximum output tokens.
    #[serde(default)]
    pub max_output_tokens: u32,
}

/// Token usage reported at the end of a stream.
///
/// The JSON spelling is upstream's (`packages/ai/src/types.ts:383`):
/// `cacheRead` / `cacheWrite` / `totalTokens`. That matters beyond cosmetics
/// — the same bytes go into the `json-events` feed, the RPC event stream and
/// the session file, so a session written here opens in the TypeScript pi
/// and vice versa.
///
/// The `alias` on each renamed field keeps files this port wrote before the
/// rename readable: they carry `cache_read` / `cache_write` / `total`, which
/// would otherwise deserialize as zeroes and quietly under-report a cache
/// hit. Writes only ever emit the upstream spelling.
///
/// `reasoning`, `cacheWrite1h` and `cost` are carried with upstream's
/// spelling and its optionality: a provider that does not report a
/// reasoning breakdown leaves the field `None` rather than claiming zero,
/// which is a different statement. `cacheWrite1h` is `None` for every
/// provider except Anthropic, which is the only one that splits the two
/// retention windows.
///
/// `cost` is required on the wire (upstream's `Usage["cost"]` is not
/// optional) and defaults to all-zero when no rate is known, so a file
/// written here stays readable by the TypeScript pi.
///
/// `Eq` is gone because cost is money in fractional dollars, exactly as
/// upstream computes it (`models.ts:891`); nothing in the workspace uses
/// `Usage` as a hash key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// Input tokens consumed.
    pub input: u32,
    /// Output tokens generated.
    pub output: u32,
    /// Cached input tokens (provider-specific; e.g. Anthropic cache reads).
    #[serde(rename = "cacheRead", default, alias = "cache_read")]
    pub cache_read: u32,
    /// Cache write tokens (Anthropic cache creation).
    #[serde(rename = "cacheWrite", default, alias = "cache_write")]
    pub cache_write: u32,
    /// Subset of [`Usage::cache_write`] written with 1-hour retention.
    /// Anthropic charges 2x the base input rate for these, which is why the
    /// split is recorded rather than inferred.
    #[serde(
        rename = "cacheWrite1h",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub cache_write_1h: Option<u32>,
    /// Reasoning / thinking tokens, when the provider reports them. A
    /// subset of [`Usage::output`], which already includes them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<u32>,
    /// Total tokens (`input + output + cache_read + cache_write`) when the
    /// provider reports it or [`Usage::fill_missing_total`] could derive it.
    #[serde(rename = "totalTokens", default, alias = "total")]
    pub total: u32,
    /// What the turn cost, in US dollars.
    #[serde(default)]
    pub cost: UsageCost,
}

/// Per-component cost of a turn, in US dollars.
///
/// Upstream's `Usage["cost"]` (`packages/ai/src/types.ts:399`). Every
/// field is separate rather than only a total because a session readout
/// shows where the money went.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageCost {
    /// Dollars spent on input tokens.
    #[serde(default)]
    pub input: f64,
    /// Dollars spent on output tokens.
    #[serde(default)]
    pub output: f64,
    /// Dollars spent reading the prompt cache.
    #[serde(rename = "cacheRead", default, alias = "cache_read")]
    pub cache_read: f64,
    /// Dollars spent writing the prompt cache, 1-hour writes already
    /// billed at their higher rate.
    #[serde(rename = "cacheWrite", default, alias = "cache_write")]
    pub cache_write: f64,
    /// Sum of the four components.
    #[serde(default)]
    pub total: f64,
}

impl UsageCost {
    /// Add `other` into this total, field by field.
    pub fn accumulate(&mut self, other: &UsageCost) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.total += other.total;
    }
}

impl Usage {
    /// Fill [`Usage::total`] from the components when the provider left it at
    /// zero.
    ///
    /// Anthropic Messages and Bedrock Converse stream only the components
    /// (`input_tokens` / `cache_read_input_tokens` / ...) and never a total;
    /// upstream computes `totalTokens = input + output + cacheRead +
    /// cacheWrite` at that point. Without this the port published
    /// `usage.total = 0` for every Anthropic turn while `input`/`output` were
    /// correct, which silently zeroes every downstream total-token readout.
    pub fn fill_missing_total(&mut self) {
        if self.total == 0 {
            self.total = self
                .input
                .saturating_add(self.output)
                .saturating_add(self.cache_read)
                .saturating_add(self.cache_write);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Api, Usage};
    use std::collections::HashSet;

    /// Every variant, so the round-trip check cannot silently skip one as the
    /// enum grows.
    const ALL: &[Api] = &[
        Api::OpenAiChatCompletions,
        Api::OpenAiResponses,
        Api::AzureOpenAiResponses,
        Api::AnthropicMessages,
        Api::GoogleGenerativeAi,
        Api::BedrockConverse,
        Api::CohereV2,
        Api::MistralConversations,
        Api::GoogleVertex,
        Api::OpenAiCodexResponses,
        Api::PiMessages,
        Api::Faux,
    ];

    /// A provider that omits the total must still publish one, and a provider
    /// that sent one must keep it.
    #[test]
    fn fill_missing_total_only_fills_a_zero() {
        let mut usage = Usage {
            input: 5,
            output: 3,
            cache_read: 1200,
            cache_write: 7,
            total: 0,
            ..Usage::default()
        };
        usage.fill_missing_total();
        assert_eq!(usage.total, 1215);

        let mut reported = Usage {
            input: 10,
            output: 1,
            cache_read: 0,
            cache_write: 0,
            total: 42,
            ..Usage::default()
        };
        reported.fill_missing_total();
        assert_eq!(reported.total, 42, "an authoritative total is preserved");
    }

    /// [`Api::api_id`] and [`Api::from_api_id`] are the two directions of one
    /// table. Round-tripping every variant and rejecting duplicate ids keeps
    /// them from drifting apart as variants are added.
    #[test]
    fn api_ids_round_trip_and_stay_unique() {
        let mut seen = HashSet::new();
        for api in ALL {
            let id = api.api_id();
            assert!(seen.insert(id), "duplicate api id `{id}`");
            assert_eq!(Api::from_api_id(id), Some(*api), "round trip for `{id}`");
        }
        assert_eq!(Api::from_api_id("not-a-real-api"), None);
    }
}
