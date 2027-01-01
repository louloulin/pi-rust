//! Static, data-driven provider registry.
//!
//! Before this module existed, everything that knew about a provider was
//! scattered across `pi-coding-agent`: the model catalog lived in
//! `main.rs::build_default_models`, and the credential / base-URL env
//! var mapping lived in `provider.rs`. Adding a provider meant editing
//! three files. The registry moves the *data* — id, display name, API
//! family, default base URL, credential env vars, base-URL override env
//! vars and the built-in model catalog — into one table, so a new
//! provider is a single [`ProviderSpec`] entry.
//!
//! The table mirrors the TypeScript upstream's `packages/ai/src/providers/*.ts`.
//! Provider ids are transcribed 1:1, because a script or config that names
//! `provider: "openai"` has to mean the same thing on both sides — upstream
//! binds that id to the Responses family, so this table does too. The Rust
//! port covers the first-party API families (`faux`, `openai`, `anthropic`,
//! `google`) plus every provider whose wire protocol one of those adapters
//! already speaks:
//!
//! * the OpenAI Chat Completions–compatible family (DeepSeek, Groq,
//!   Cerebras, Moonshot AI, Z.AI, OpenRouter, Together, Fireworks, Baseten,
//!   NVIDIA, Hugging Face, Xiaomi, Ant Ling, the Qwen and Xiaomi token
//!   plans), whose members only differ by base URL, credential and model
//!   ids;
//! * `xai`, which speaks the OpenAI **Responses** API against a different
//!   host and credential than `openai`;
//! * `minimax` / `minimax-cn` and `vercel-ai-gateway`, which speak the
//!   **Anthropic Messages** protocol from a non-Anthropic host and reuse
//!   [`super::anthropic::AnthropicProvider`].
//!
//! Providers that speak a wire protocol this build has no adapter for
//! (Bedrock Converse, Cohere v2, Mistral conversations, Azure/Vertex
//! variants) are intentionally absent until their adapters land, as are
//! the OAuth/subscription-first providers (`github-copilot`,
//! `openai-codex`, `kimi-coding`), whose auth flow is not ported yet.
//!
//! All entries in [`BUILTIN_PROVIDERS`] use one of the adapters in
//! [`super`]: [`pi_protocol::Api::OpenAiChatCompletions`] maps to
//! [`super::openai::OpenAiProvider`],
//! [`pi_protocol::Api::OpenAiResponses`] to
//! [`super::openai_responses::OpenAiResponsesProvider`], and so on.

use pi_protocol::{Api, ThinkingLevel};
use serde::{Deserialize, Serialize};

/// Per-1M-token pricing for one model, in **micro-USD** (USD × 1e6).
///
/// Prices are stored as integers so [`ModelSpec`] can stay `Copy + Eq`
/// and the whole catalog can live in a `const` table. Sub-cent prices
/// survive the encoding: `$0.075` per 1M tokens is `75_000`. Use the
/// `*_usd` accessors to render the published dollar figures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pricing {
    /// Price per 1M input tokens.
    pub input_micro_usd: u64,
    /// Price per 1M output tokens.
    pub output_micro_usd: u64,
    /// Price per 1M cached input (prompt-cache read) tokens.
    pub cache_read_micro_usd: u64,
    /// Price per 1M cache-write tokens. `0` when the vendor does not
    /// charge a separate cache-write rate.
    pub cache_write_micro_usd: u64,
}

impl Pricing {
    /// Build a pricing entry from micro-USD per-1M-token rates.
    pub const fn micro_usd(input: u64, output: u64, cache_read: u64, cache_write: u64) -> Self {
        Self {
            input_micro_usd: input,
            output_micro_usd: output,
            cache_read_micro_usd: cache_read,
            cache_write_micro_usd: cache_write,
        }
    }

    /// Input price in USD per 1M tokens.
    pub fn input_usd(&self) -> f64 {
        self.input_micro_usd as f64 / 1_000_000.0
    }

    /// Output price in USD per 1M tokens.
    pub fn output_usd(&self) -> f64 {
        self.output_micro_usd as f64 / 1_000_000.0
    }

    /// Cached-input price in USD per 1M tokens.
    pub fn cache_read_usd(&self) -> f64 {
        self.cache_read_micro_usd as f64 / 1_000_000.0
    }

    /// Cache-write price in USD per 1M tokens.
    pub fn cache_write_usd(&self) -> f64 {
        self.cache_write_micro_usd as f64 / 1_000_000.0
    }

    /// `true` when every rate is zero (e.g. a provider that does not
    /// publish pricing).
    pub fn is_free(&self) -> bool {
        self.input_micro_usd == 0
            && self.output_micro_usd == 0
            && self.cache_read_micro_usd == 0
            && self.cache_write_micro_usd == 0
    }
}

/// One model in a provider's built-in catalog.
///
/// The adapter only needs `id`; `label`, `context_window`,
/// `max_output_tokens` and `pricing` feed `pi list-models` and the TUI.
/// They mirror the upstream generated catalog, which is not checked into
/// the repository, so they are curated here and may drift from the
/// vendor's live values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSpec {
    /// Model id sent on the wire (e.g. `deepseek-v4-pro`).
    pub id: &'static str,
    /// Human-readable label shown by `pi list-models`.
    pub label: &'static str,
    /// Context window size in tokens.
    pub context_window: u32,
    /// Maximum output tokens.
    pub max_output_tokens: u32,
    /// Per-1M-token pricing when the vendor publishes it.
    pub pricing: Option<Pricing>,
    /// Whether the model exposes a thinking / reasoning level (upstream
    /// `Model.reasoning`). `None` means "not recorded", and the thinking
    /// layer falls back to its id heuristic — see [`model_reasoning`].
    pub reasoning: Option<bool>,
    /// Wire family this model uses when it differs from the provider
    /// default ([`ProviderSpec::api`]).
    ///
    /// Upstream records `api` per model, and six providers genuinely route
    /// one id across several families — `openrouter` serves both
    /// `openai-completions` and `anthropic-messages` models, `opencode`
    /// four families. `None` means "same as the provider"; `Some(api)`
    /// overrides it for this row alone, which is what
    /// [`ProviderSpec::model_api`] resolves.
    pub api: Option<Api>,
    /// Whether the model accepts image input (upstream `Model.input`
    /// contains `"image"`). `None` means "not recorded".
    pub input_image: Option<bool>,
    /// Upstream `Model.thinkingLevelMap`: per-level provider value, `None`
    /// standing for upstream's `null` (level unsupported). A level missing
    /// from the slice is upstream's `undefined`.
    pub thinking_level_map: &'static [(ThinkingLevel, Option<&'static str>)],
    /// Upstream `Model.compat`, as the JSON object text the catalog carries.
    /// Read through [`crate::model_meta::ModelMeta`]; `None` when absent.
    pub compat: Option<&'static str>,
}

impl ModelSpec {
    /// Build a spec from its id and label, defaulting the token limits.
    pub const fn new(id: &'static str, label: &'static str) -> Self {
        Self {
            id,
            label,
            context_window: 128_000,
            max_output_tokens: 32_768,
            pricing: None,
            reasoning: None,
            api: None,
            input_image: None,
            thinking_level_map: &[],
            compat: None,
        }
    }

    /// Override the token limits.
    pub const fn with_limits(mut self, context_window: u32, max_output_tokens: u32) -> Self {
        self.context_window = context_window;
        self.max_output_tokens = max_output_tokens;
        self
    }

    /// Attach per-1M-token pricing.
    pub const fn with_pricing(mut self, pricing: Pricing) -> Self {
        self.pricing = Some(pricing);
        self
    }

    /// Record whether the model reasons.
    ///
    /// Set this where the upstream catalog says so and the id heuristic would
    /// get it wrong — `deepseek-v4-flash` is a reasoning model whose id
    /// carries no `o3`/`gpt-5`/`thinking` token, so inference reads it as
    /// non-reasoning while the vendor's catalog records `reasoning: true`.
    pub const fn with_reasoning(mut self, reasoning: bool) -> Self {
        self.reasoning = Some(reasoning);
        self
    }

    /// Record whether the model accepts image input.
    pub const fn with_input_image(mut self, image: bool) -> Self {
        self.input_image = Some(image);
        self
    }

    /// Attach upstream's `thinkingLevelMap`.
    pub const fn with_thinking_level_map(
        mut self,
        map: &'static [(ThinkingLevel, Option<&'static str>)],
    ) -> Self {
        self.thinking_level_map = map;
        self
    }

    /// Attach upstream's `compat` object (JSON text).
    pub const fn with_compat(mut self, compat: &'static str) -> Self {
        self.compat = Some(compat);
        self
    }

    /// Override the wire family for this row alone.
    ///
    /// Only needed on the multi-api providers; a single-family provider
    /// leaves every row at `None` and inherits [`ProviderSpec::api`].
    pub const fn with_api(mut self, api: Api) -> Self {
        self.api = Some(api);
        self
    }
}

/// Static description of one provider.
///
/// A `ProviderSpec` carries everything needed to build the provider's
/// streaming adapter and to populate the model catalog — no per-provider
/// code path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderSpec {
    /// Provider id, matching `Model.provider` and the upstream catalog
    /// key (e.g. `deepseek`).
    pub id: &'static str,
    /// Display name (e.g. `DeepSeek`).
    pub display_name: &'static str,
    /// API family the adapter speaks for this provider.
    pub api: Api,
    /// Base URL used when no base-URL override env var is set. Empty for
    /// providers that need no transport (faux).
    pub default_base_url: &'static str,
    /// Credential env vars in priority order. Empty when no credential
    /// is required (faux) or the provider is OAuth-first.
    pub api_key_env: &'static [&'static str],
    /// Base-URL override env vars in priority order. Empty when the
    /// provider has no override.
    pub base_url_env: &'static [&'static str],
    /// Built-in model catalog.
    pub models: &'static [ModelSpec],
    /// Per-family base URLs for the providers whose families live at
    /// different paths on one host (Cloudflare's `/anthropic` vs `/compat`
    /// vs `/openai`, OpenCode's bare `/zen` vs `/zen/v1`). Empty for every
    /// provider whose families share [`ProviderSpec::default_base_url`].
    ///
    /// Upstream records the URL per *model*; keying it by family keeps the
    /// table one entry per provider while still routing each family to the
    /// host it actually needs.
    pub base_url_by_api: &'static [(Api, &'static str)],
    /// Optional OAuth login descriptor. Set on OAuth-first providers
    /// (`github-copilot`, `openai-codex`, `kimi-coding`) — runtime
    /// discovers the flow via [`crate::auth::oauth_registry`].
    pub oauth: Option<OAuthSpec>,
}

/// OAuth login flow descriptor (`packages/ai/src/auth/oauth.ts` mirror).
///
/// The flow's actual HTTP work (device-code poll, callback server,
/// token refresh) lives behind an `OAuthFlow` trait registered in
/// [`crate::auth::oauth_registry`]; this struct only carries the static
/// metadata the TUI needs to render the login dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthSpec {
    /// Login button label, e.g. "Sign in with GitHub".
    pub login_label: &'static str,
    /// Authorization URL the user opens (callback flow) or the issuer
    /// shown beside the device code.
    pub auth_url: &'static str,
    /// Flow kind.
    pub kind: OAuthKindSpec,
}

/// How a provider's OAuth flow is driven, as the login UI needs to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum OAuthKindSpec {
    /// OAuth callback server: open browser to `auth_url`, listen on a
    /// local port, exchange the callback for a token.
    Callback {
        /// Inclusive local port range the callback server may bind.
        port_range: (u16, u16),
    },
    /// OAuth device code: show URL + user code, poll until the user
    /// completes authorization at the URL.
    DeviceCode {
        /// Polling interval the provider asks for, in milliseconds.
        interval_ms: u32,
    },
    /// OAuth manual: user pastes the redirect URL or pasted code.
    Manual,
}

impl ProviderSpec {
    /// Whether a credential is required to register an adapter.
    pub fn requires_api_key(&self) -> bool {
        !self.api_key_env.is_empty()
    }

    /// The wire family `model_id` speaks, preferring the row's own `api`
    /// over the provider default.
    ///
    /// Upstream's `ProviderBody.models[].api` wins over the provider-level
    /// `api`, which is how a single provider id serves several families.
    /// An unknown model id falls back to the provider default, matching
    /// "the provider's protocol is what we would have used".
    pub fn model_api(&self, model_id: &str) -> Api {
        self.models
            .iter()
            .find(|model| model.id == model_id)
            .and_then(|model| model.api)
            .unwrap_or(self.api)
    }

    /// Every distinct wire family this provider's catalog uses, the
    /// provider default first.
    ///
    /// The router registers one adapter per family, so this is exactly the
    /// set it must build for the provider to be fully reachable.
    pub fn model_apis(&self) -> Vec<Api> {
        let mut apis = vec![self.api];
        for model in self.models {
            if let Some(api) = model.api {
                if !apis.contains(&api) {
                    apis.push(api);
                }
            }
        }
        apis
    }

    /// Base URL to dial for `api`, falling back to the provider default.
    ///
    /// `{PLACEHOLDER}` segments survive to the router, which substitutes
    /// them from the environment (`{CLOUDFLARE_ACCOUNT_ID}`,
    /// `{CLOUDFLARE_GATEWAY_ID}`, `{location}`) exactly as upstream's
    /// `resolveCloudflareModel` / Vertex client do.
    pub fn base_url_for_api(&self, api: Api) -> &'static str {
        self.base_url_by_api
            .iter()
            .find(|(family, _)| *family == api)
            .map(|(_, url)| *url)
            .unwrap_or(self.default_base_url)
    }

    /// Pricing for `model_id` in this provider's catalog, if declared.
    pub fn pricing_for(&self, model_id: &str) -> Option<Pricing> {
        self.models
            .iter()
            .find(|model| model.id == model_id)
            .and_then(|model| model.pricing)
    }

    /// Whether an empty [`ProviderSpec::default_base_url`] is legitimate.
    ///
    /// Most providers have one fixed host. These two do not: Azure assembles
    /// its base URL from `AZURE_OPENAI_BASE_URL` or
    /// `AZURE_OPENAI_RESOURCE_NAME` at request time, and Bedrock's host is a
    /// function of the region — a baked-in default would override the
    /// operator's `AWS_REGION`.
    pub fn base_url_is_env_only(&self) -> bool {
        matches!(self.id, "azure-openai-responses" | "amazon-bedrock")
    }
}

// ---------------------------------------------------------------------------
// Model catalogues
// ---------------------------------------------------------------------------
//
// The tables come from `generated_catalog.rs`, which is emitted from the same
// `packages/ai/src/providers/data/*.json` the TypeScript build reads. Run
// `python3 pi-rust/scripts/parity/generate_model_catalog.py` to regenerate and
// `--check` to fail on drift. Nothing here is typed by hand any more, so the
// 349-of-1513 drift documented in `docs/PARITY_VERIFICATION_2026-10-12.md`
// cannot come back silently.
//
// Two families are deliberately *not* in the generated module and stay here:
//
// * `faux` — the offline/test stub, which upstream does not ship.
// * `xai`'s table is generated, but `amazon-bedrock`'s host is region-derived
//   (see `ProviderSpec::base_url_is_env_only`), which is a spec-level concern
//   rather than a catalogue one.
use super::generated_catalog::*;

/// The first-party faux provider used by tests and offline runs.
const FAUX_MODELS: &[ModelSpec] =
    &[ModelSpec::new("faux-model", "Faux test model").with_limits(8_192, 1_024)];

/// The first-party providers plus the OpenAI-compatible family.
///
/// First-party providers (faux / openai / anthropic / google) come first so `pi list-models` and error messages keep their
/// historical ordering; the family is appended alphabetically.
pub const BUILTIN_PROVIDERS: &[ProviderSpec] = &[
    ProviderSpec {
        id: "faux",
        display_name: "Faux",
        api: Api::Faux,
        default_base_url: "",
        api_key_env: &[],
        base_url_env: &[],
        models: FAUX_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "openai",
        display_name: "OpenAI",
        api: Api::OpenAiResponses,
        default_base_url: "https://api.openai.com/v1",
        api_key_env: &["OPENAI_API_KEY"],
        base_url_env: &["OPENAI_BASE_URL"],
        models: OPENAI_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "azure-openai-responses",
        display_name: "Azure OpenAI",
        api: Api::AzureOpenAiResponses,
        default_base_url: "",
        api_key_env: &["AZURE_OPENAI_API_KEY"],
        base_url_env: &["AZURE_OPENAI_BASE_URL"],
        models: AZURE_OPENAI_RESPONSES_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "amazon-bedrock",
        display_name: "Amazon Bedrock",
        api: Api::BedrockConverse,
        // Empty on purpose: the host depends on the region, which the
        // adapter resolves per request. A fixed default would override
        // `AWS_REGION`.
        default_base_url: "",
        // `AWS_BEARER_TOKEN_BEDROCK` is the only real single-token
        // credential. The IAM key *pair*, `AWS_PROFILE` and the container /
        // web-identity sources are ambient credentials that
        // `get_env_api_key` already detects, and which report the
        // `AUTHENTICATED` sentinel rather than a key value — listing them
        // here would hand the adapter a half a credential and would
        // register a lone `AWS_ACCESS_KEY_ID` as a usable API key.
        api_key_env: &["AWS_BEARER_TOKEN_BEDROCK"],
        base_url_env: &["AWS_BEDROCK_BASE_URL"],
        models: AMAZON_BEDROCK_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "anthropic",
        display_name: "Anthropic",
        api: Api::AnthropicMessages,
        default_base_url: "https://api.anthropic.com",
        api_key_env: &[
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_OAUTH_TOKEN",
        ],
        base_url_env: &["ANTHROPIC_BASE_URL"],
        models: ANTHROPIC_MODELS,
        base_url_by_api: &[],
        // Claude Pro/Max subscription login, besides the API key / tokens.
        oauth: Some(OAuthSpec {
            login_label: "Sign in with Claude Pro/Max",
            auth_url: "https://claude.ai/oauth/authorize",
            kind: OAuthKindSpec::Callback {
                port_range: (53692, 53692),
            },
        }),
    },
    ProviderSpec {
        id: "google",
        display_name: "Google",
        api: Api::GoogleGenerativeAi,
        default_base_url: "https://generativelanguage.googleapis.com/v1beta",
        api_key_env: &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        base_url_env: &["GEMINI_BASE_URL", "GOOGLE_BASE_URL"],
        models: GOOGLE_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "ant-ling",
        display_name: "Ant Ling",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://api.ant-ling.com/v1",
        api_key_env: &["ANT_LING_API_KEY"],
        base_url_env: &["ANT_LING_BASE_URL"],
        models: ANT_LING_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "baseten",
        display_name: "Baseten",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://inference.baseten.co/v1",
        api_key_env: &["BASETEN_API_KEY"],
        base_url_env: &["BASETEN_BASE_URL"],
        models: BASETEN_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "cerebras",
        display_name: "Cerebras",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://api.cerebras.ai/v1",
        api_key_env: &["CEREBRAS_API_KEY"],
        base_url_env: &["CEREBRAS_BASE_URL"],
        models: CEREBRAS_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "deepseek",
        display_name: "DeepSeek",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://api.deepseek.com",
        api_key_env: &["DEEPSEEK_API_KEY"],
        base_url_env: &["DEEPSEEK_BASE_URL"],
        models: DEEPSEEK_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "fireworks",
        display_name: "Fireworks AI",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://api.fireworks.ai/inference",
        api_key_env: &["FIREWORKS_API_KEY"],
        base_url_env: &["FIREWORKS_BASE_URL"],
        models: FIREWORKS_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "groq",
        display_name: "Groq",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://api.groq.com/openai/v1",
        api_key_env: &["GROQ_API_KEY"],
        base_url_env: &["GROQ_BASE_URL"],
        models: GROQ_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "huggingface",
        display_name: "Hugging Face",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://router.huggingface.co/v1",
        api_key_env: &["HF_TOKEN"],
        base_url_env: &["HUGGINGFACE_BASE_URL"],
        models: HUGGINGFACE_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "meta",
        display_name: "Meta",
        api: Api::OpenAiResponses,
        default_base_url: "https://api.meta.ai/v1",
        api_key_env: &["META_API_KEY"],
        base_url_env: &["META_BASE_URL"],
        models: META_MODELS,
        base_url_by_api: &[],
        // Muse subscription login: device-code identity, exchanged for a
        // short-lived Model API key (see `auth::oauth::meta`).
        oauth: Some(OAuthSpec {
            login_label: "Sign in with Meta",
            auth_url: "https://auth.meta.com/oidc/device/authorization/",
            kind: OAuthKindSpec::DeviceCode { interval_ms: 5_000 },
        }),
    },
    ProviderSpec {
        id: "minimax",
        display_name: "MiniMax",
        api: Api::AnthropicMessages,
        default_base_url: "https://api.minimax.io/anthropic",
        api_key_env: &["MINIMAX_API_KEY"],
        base_url_env: &["MINIMAX_BASE_URL"],
        models: MINIMAX_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "minimax-cn",
        display_name: "MiniMax CN",
        api: Api::AnthropicMessages,
        default_base_url: "https://api.minimaxi.com/anthropic",
        api_key_env: &["MINIMAX_CN_API_KEY"],
        base_url_env: &["MINIMAX_CN_BASE_URL"],
        models: MINIMAX_CN_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "mistral",
        display_name: "Mistral",
        api: Api::MistralConversations,
        default_base_url: "https://api.mistral.ai",
        api_key_env: &["MISTRAL_API_KEY"],
        base_url_env: &["MISTRAL_BASE_URL"],
        models: MISTRAL_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "moonshotai",
        display_name: "Moonshot AI",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://api.moonshot.ai/v1",
        api_key_env: &["MOONSHOT_API_KEY"],
        base_url_env: &["MOONSHOT_BASE_URL"],
        models: MOONSHOTAI_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "moonshotai-cn",
        display_name: "Moonshot AI (China)",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://api.moonshot.cn/v1",
        api_key_env: &["MOONSHOT_API_KEY"],
        base_url_env: &["MOONSHOT_CN_BASE_URL"],
        models: MOONSHOTAI_CN_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "nvidia",
        display_name: "NVIDIA",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://integrate.api.nvidia.com/v1",
        api_key_env: &["NVIDIA_API_KEY"],
        base_url_env: &["NVIDIA_BASE_URL"],
        models: NVIDIA_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "openrouter",
        display_name: "OpenRouter",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://openrouter.ai/api/v1",
        api_key_env: &["OPENROUTER_API_KEY"],
        base_url_env: &["OPENROUTER_BASE_URL"],
        models: OPENROUTER_MODELS,
        // OpenRouter takes an API key *or* an OAuth login, unlike the
        // OAuth-first providers above, which have no env var at all — so
        // `api_key_env` stays and the login button is an extra option.
        base_url_by_api: &[],
        oauth: Some(OAuthSpec {
            login_label: "Sign in with OpenRouter",
            auth_url: "https://openrouter.ai/auth",
            kind: OAuthKindSpec::Callback { port_range: (0, 0) },
        }),
    },
    ProviderSpec {
        id: "qwen-token-plan",
        display_name: "Qwen Token Plan",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1",
        api_key_env: &["QWEN_TOKEN_PLAN_API_KEY"],
        base_url_env: &["QWEN_TOKEN_PLAN_BASE_URL"],
        models: QWEN_TOKEN_PLAN_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "qwen-token-plan-cn",
        display_name: "Qwen Token Plan CN",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1",
        api_key_env: &["QWEN_TOKEN_PLAN_CN_API_KEY"],
        base_url_env: &["QWEN_TOKEN_PLAN_CN_BASE_URL"],
        models: QWEN_TOKEN_PLAN_CN_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "qwen-token-plan-individual",
        display_name: "Qwen Token Plan Individual",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1",
        api_key_env: &["QWEN_TOKEN_PLAN_API_KEY"],
        base_url_env: &["QWEN_TOKEN_PLAN_INDIVIDUAL_BASE_URL"],
        models: QWEN_TOKEN_PLAN_INDIVIDUAL_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "together",
        display_name: "Together AI",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://api.together.ai/v1",
        api_key_env: &["TOGETHER_API_KEY"],
        base_url_env: &["TOGETHER_BASE_URL"],
        models: TOGETHER_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "vercel-ai-gateway",
        display_name: "Vercel AI Gateway",
        api: Api::AnthropicMessages,
        default_base_url: "https://ai-gateway.vercel.sh",
        api_key_env: &["AI_GATEWAY_API_KEY"],
        base_url_env: &["AI_GATEWAY_BASE_URL"],
        models: VERCEL_AI_GATEWAY_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "radius",
        display_name: "Radius",
        api: Api::PiMessages,
        default_base_url: "https://radius.pi.dev/v1",
        api_key_env: &["RADIUS_API_KEY"],
        base_url_env: &["RADIUS_BASE_URL"],
        models: RADIUS_MODELS,
        base_url_by_api: &[],
        oauth: Some(OAuthSpec {
            login_label: "Sign in with Radius",
            auth_url: "https://radius.pi.dev/v1/oauth",
            kind: OAuthKindSpec::Callback {
                port_range: (1456, 1456),
            },
        }),
    },
    ProviderSpec {
        id: "xai",
        display_name: "xAI",
        api: Api::OpenAiResponses,
        default_base_url: "https://api.x.ai/v1",
        api_key_env: &["XAI_API_KEY"],
        base_url_env: &["XAI_BASE_URL"],
        models: XAI_MODELS,
        base_url_by_api: &[],
        oauth: Some(OAuthSpec {
            login_label: "Sign in with SuperGrok or X Premium",
            auth_url: "https://auth.x.ai/oauth2/device/code",
            kind: OAuthKindSpec::DeviceCode { interval_ms: 5_000 },
        }),
    },
    ProviderSpec {
        id: "xiaomi",
        display_name: "Xiaomi MiMo",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://api.xiaomimimo.com/v1",
        api_key_env: &["XIAOMI_API_KEY"],
        base_url_env: &["XIAOMI_BASE_URL"],
        models: XIAOMI_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "xiaomi-token-plan-ams",
        display_name: "Xiaomi Token Plan AMS",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://token-plan-ams.xiaomimimo.com/v1",
        api_key_env: &["XIAOMI_TOKEN_PLAN_AMS_API_KEY"],
        base_url_env: &["XIAOMI_TOKEN_PLAN_AMS_BASE_URL"],
        models: XIAOMI_TOKEN_PLAN_AMS_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "xiaomi-token-plan-cn",
        display_name: "Xiaomi Token Plan CN",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://token-plan-cn.xiaomimimo.com/v1",
        api_key_env: &["XIAOMI_TOKEN_PLAN_CN_API_KEY"],
        base_url_env: &["XIAOMI_TOKEN_PLAN_CN_BASE_URL"],
        models: XIAOMI_TOKEN_PLAN_CN_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "xiaomi-token-plan-sgp",
        display_name: "Xiaomi Token Plan SGP",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://token-plan-sgp.xiaomimimo.com/v1",
        api_key_env: &["XIAOMI_TOKEN_PLAN_SGP_API_KEY"],
        base_url_env: &["XIAOMI_TOKEN_PLAN_SGP_BASE_URL"],
        models: XIAOMI_TOKEN_PLAN_SGP_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "zai",
        display_name: "Z.AI",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://api.z.ai/api/coding/paas/v4",
        api_key_env: &["ZAI_API_KEY"],
        base_url_env: &["ZAI_BASE_URL"],
        models: ZAI_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    ProviderSpec {
        id: "zai-coding-cn",
        display_name: "Z.AI Coding (China)",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://open.bigmodel.cn/api/coding/paas/v4",
        api_key_env: &["ZAI_CODING_CN_API_KEY"],
        base_url_env: &["ZAI_CODING_CN_BASE_URL"],
        models: ZAI_CODING_CN_MODELS,
        base_url_by_api: &[],
        oauth: None,
    },
    // OAuth-first providers — credential arrives via OAuth, not via env var.
    // `api_key_env` is empty so `build_provider_auth_registry()` will not
    // register an API-key path; `oauth: Some(...)` is what the TUI looks
    // at to surface the login button. The actual flow (device code, callback
    // server, manual paste) is registered in `crate::auth::oauth_registry`.
    ProviderSpec {
        id: "github-copilot",
        display_name: "GitHub Copilot",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://api.individual.githubcopilot.com",
        // Upstream accepts a `COPILOT_GITHUB_TOKEN` API key as well as the
        // device-code OAuth flow below; both reach the same account.
        api_key_env: &["COPILOT_GITHUB_TOKEN"],
        base_url_env: &[],
        // All 35 upstream models; the 29 non-Chat-Completions rows carry
        // their own family and stay unreachable until the router has a
        // credential for them (the OAuth flow is still unported).
        models: GITHUB_COPILOT_MODELS,
        base_url_by_api: &[],
        oauth: Some(OAuthSpec {
            login_label: "Sign in with GitHub",
            auth_url: "https://github.com/login/device",
            kind: OAuthKindSpec::DeviceCode { interval_ms: 5_000 },
        }),
    },
    ProviderSpec {
        id: "openai-codex",
        display_name: "OpenAI Codex",
        // The ChatGPT backend speaks its own Responses dialect
        // (`openai-codex-responses`); the family is catalogued so
        // `--list-models` shows the six ids, but no adapter ships for it yet
        // (see `build_adapter`), so the models stay unreachable.
        api: Api::OpenAiCodexResponses,
        default_base_url: "https://chatgpt.com/backend-api",
        api_key_env: &[],
        base_url_env: &[],
        models: OPENAI_CODEX_MODELS,
        base_url_by_api: &[],
        oauth: Some(OAuthSpec {
            login_label: "Sign in with OpenAI",
            auth_url: "https://auth.openai.com/codex",
            kind: OAuthKindSpec::Callback {
                port_range: (1455, 1455),
            },
        }),
    },
    ProviderSpec {
        id: "kimi-coding",
        display_name: "Kimi For Coding",
        api: Api::AnthropicMessages,
        default_base_url: "https://api.kimi.com/coding",
        // Upstream offers both routes to the same account: an API key from
        // `KIMI_API_KEY`, or the subscription OAuth flow registered below.
        api_key_env: &["KIMI_API_KEY"],
        base_url_env: &[],
        models: KIMI_CODING_MODELS,
        base_url_by_api: &[],
        oauth: Some(OAuthSpec {
            login_label: "Sign in with Kimi",
            auth_url: "https://kimi.moonshot.cn/oauth",
            kind: OAuthKindSpec::Manual,
        }),
    },
    // ------------------------------------------------------------------
    // LUM-1XXX parity: the five providers the first port pass shipped
    // without. Catalogues are the upstream snapshots verbatim; the two
    // families this build has no adapter for (`google-vertex`,
    // `openai-codex-responses`) are catalogued but not registered, so
    // `--list-models` is complete and `require` still reports the gap.
    // ------------------------------------------------------------------
    ProviderSpec {
        id: "cloudflare-ai-gateway",
        display_name: "Cloudflare AI Gateway",
        // Upstream routes one id across three families, each at its own path
        // under the account/gateway pair; `{...}` segments are substituted
        // from the environment by `expand_base_url`.
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://gateway.ai.cloudflare.com/v1/{CLOUDFLARE_ACCOUNT_ID}/{CLOUDFLARE_GATEWAY_ID}/compat",
        base_url_by_api: &[
            (
                Api::AnthropicMessages,
                "https://gateway.ai.cloudflare.com/v1/{CLOUDFLARE_ACCOUNT_ID}/{CLOUDFLARE_GATEWAY_ID}/anthropic",
            ),
            (
                Api::OpenAiResponses,
                "https://gateway.ai.cloudflare.com/v1/{CLOUDFLARE_ACCOUNT_ID}/{CLOUDFLARE_GATEWAY_ID}/openai",
            ),
        ],
        api_key_env: &["CLOUDFLARE_API_KEY"],
        // Not a base-URL *override*: the account / gateway ids fill the
        // `{...}` placeholders in the host template, and the template itself
        // is fixed, so an override var would have nothing to override.
        base_url_env: &[],
        models: CLOUDFLARE_AI_GATEWAY_MODELS,
        oauth: None,
    },
    ProviderSpec {
        id: "cloudflare-workers-ai",
        display_name: "Cloudflare Workers AI",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://api.cloudflare.com/client/v4/accounts/{CLOUDFLARE_ACCOUNT_ID}/ai/v1",
        base_url_by_api: &[],
        api_key_env: &["CLOUDFLARE_API_KEY"],
        base_url_env: &[],
        models: CLOUDFLARE_WORKERS_AI_MODELS,
        oauth: None,
    },
    ProviderSpec {
        id: "google-vertex",
        display_name: "Google Vertex AI",
        api: Api::GoogleVertex,
        default_base_url: "https://{location}-aiplatform.googleapis.com",
        base_url_by_api: &[],
        api_key_env: &["GOOGLE_CLOUD_API_KEY"],
        base_url_env: &[],
        models: GOOGLE_VERTEX_MODELS,
        oauth: None,
    },
    ProviderSpec {
        id: "opencode",
        display_name: "OpenCode Zen",
        api: Api::OpenAiChatCompletions,
        // The Anthropic family lives at the bare root (the adapter appends
        // `/v1/messages`); the other three share the `/v1` prefix.
        default_base_url: "https://opencode.ai/zen/v1",
        base_url_by_api: &[(Api::AnthropicMessages, "https://opencode.ai/zen")],
        api_key_env: &["OPENCODE_API_KEY"],
        base_url_env: &["OPENCODE_BASE_URL"],
        models: OPENCODE_MODELS,
        oauth: None,
    },
    ProviderSpec {
        id: "opencode-go",
        display_name: "OpenCode Go",
        api: Api::OpenAiChatCompletions,
        default_base_url: "https://opencode.ai/zen/go/v1",
        base_url_by_api: &[(Api::AnthropicMessages, "https://opencode.ai/zen/go")],
        api_key_env: &["OPENCODE_API_KEY"],
        base_url_env: &["OPENCODE_GO_BASE_URL"],
        models: OPENCODE_GO_MODELS,
        oauth: None,
    },
];

/// Provider ids upstream accepts for a built-in provider this registry keeps
/// under an older id: v1.3.0 renamed `azure-openai-responses` to `azure`,
/// and both spellings must resolve (`--provider azure`, stored sessions
/// that name the old id).
pub const PROVIDER_ID_ALIASES: &[(&str, &str)] = &[("azure", "azure-openai-responses")];

/// The registry id for `id`, resolving [`PROVIDER_ID_ALIASES`]; any other id
/// is returned unchanged.
pub fn canonical_provider_id(id: &str) -> &str {
    PROVIDER_ID_ALIASES
        .iter()
        .find(|(alias, _)| *alias == id)
        .map_or(id, |(_, canonical)| canonical)
}

/// Look up a provider spec by id (or alias, see [`canonical_provider_id`]).
pub fn find_provider(id: &str) -> Option<&'static ProviderSpec> {
    let id = canonical_provider_id(id);
    BUILTIN_PROVIDERS.iter().find(|spec| spec.id == id)
}

/// Credential env vars for `provider`, in priority order.
///
/// Empty for providers that need no credential (faux) or that are unknown.
pub fn api_key_env_vars(provider: &str) -> &'static [&'static str] {
    find_provider(provider)
        .map(|spec| spec.api_key_env)
        .unwrap_or(&[])
}

/// The `Model.reasoning` flag the built-in catalog records for
/// `(provider, model_id)`, or `None` when it records none.
///
/// `pi-protocol::Model` deliberately carries no such field (it has hundreds of
/// literal construction sites), so the thinking layer asks here instead. The
/// catalog is the source of truth; an unrecorded entry returns `None` and the
/// caller falls back to its id heuristic.
pub fn model_reasoning(provider: &str, model_id: &str) -> Option<bool> {
    find_provider(provider)?
        .models
        .iter()
        .find(|model| model.id == model_id)
        .and_then(|model| model.reasoning)
}

/// The built-in catalog row for `(provider, model_id)`.
pub fn find_model_spec(provider: &str, model_id: &str) -> Option<&'static ModelSpec> {
    find_provider(provider)?
        .models
        .iter()
        .find(|model| model.id == model_id)
}

/// Base-URL override env vars for `provider`, in priority order.
pub fn base_url_env_vars(provider: &str) -> &'static [&'static str] {
    find_provider(provider)
        .map(|spec| spec.base_url_env)
        .unwrap_or(&[])
}

/// Default base URL for `provider`, or `None` when unknown.
pub fn default_base_url(provider: &str) -> Option<&'static str> {
    find_provider(provider).map(|spec| spec.default_base_url)
}

/// Pricing for a `provider` / `model_id` pair, or `None` when the
/// provider or model is unknown or publishes no pricing.
pub fn model_pricing(provider: &str, model_id: &str) -> Option<Pricing> {
    find_provider(provider).and_then(|spec| spec.pricing_for(model_id))
}

/// All provider ids in catalog order.
pub fn provider_ids() -> impl Iterator<Item = &'static str> {
    BUILTIN_PROVIDERS.iter().map(|spec| spec.id)
}

/// What one turn cost, in US dollars.
///
/// A transcription of `calculateCost` (`packages/ai/src/models.ts:891`),
/// down to the 2x multiplier Anthropic charges for a 1-hour cache write —
/// upstream splits `cacheWrite` by `cacheWrite1h` for exactly that reason,
/// which is why [`Usage::cache_write_1h`] exists.
///
/// Two deliberate differences, both because the Rust catalog does not carry
/// the data:
///
/// * Upstream picks a pricing *tier* when the request's input exceeds a
///   threshold. `ModelSpec` has no tiers, so this port always uses the
///   base rate. The handful of upstream models with tiers are over-billed
///   on the largest requests rather than silently wrong everywhere.
/// * A model with no published pricing yields a zeroed [`UsageCost`]
///   rather than `None`. Upstream's `cost` is not optional on the wire,
///   and a zero reads as "free" where "unknown" is the truth; the
///   `--list-models` output is where a missing rate is visible.
pub fn usage_cost(
    model: &pi_protocol::Model,
    usage: &pi_protocol::Usage,
) -> pi_protocol::UsageCost {
    use pi_protocol::UsageCost;
    let Some(pricing) = model_pricing(model.provider.0.as_str(), &model.id) else {
        return UsageCost::default();
    };
    let per_million = 1_000_000.0;
    let input = pricing.input_usd() / per_million * f64::from(usage.input);
    let output = pricing.output_usd() / per_million * f64::from(usage.output);
    let cache_read = pricing.cache_read_usd() / per_million * f64::from(usage.cache_read);
    // Anthropic bills 1-hour cache writes at twice the base input rate, so
    // they cannot be folded into the same term as the 5-minute writes.
    let long_write = usage.cache_write_1h.unwrap_or(0).min(usage.cache_write);
    let short_write = usage.cache_write.saturating_sub(long_write);
    let cache_write = pricing.cache_write_usd() / per_million * f64::from(short_write)
        + pricing.input_usd() * 2.0 / per_million * f64::from(long_write);
    UsageCost {
        input,
        output,
        cache_read,
        cache_write,
        total: input + output + cache_read + cache_write,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn provider_ids_are_unique() {
        let mut seen = HashSet::new();
        for spec in BUILTIN_PROVIDERS {
            assert!(seen.insert(spec.id), "duplicate provider id `{}`", spec.id);
        }
    }

    #[test]
    fn model_ids_are_unique_per_provider() {
        for spec in BUILTIN_PROVIDERS {
            let mut seen = HashSet::new();
            for model in spec.models {
                assert!(
                    seen.insert(model.id),
                    "duplicate model `{}` on provider `{}`",
                    model.id,
                    spec.id
                );
            }
        }
    }

    #[test]
    fn api_key_env_vars_are_unique_per_provider() {
        for spec in BUILTIN_PROVIDERS {
            let mut seen = HashSet::new();
            for var in spec.api_key_env {
                assert!(
                    seen.insert(*var),
                    "duplicate credential env var `{var}` on provider `{}`",
                    spec.id
                );
            }
        }
    }

    #[test]
    fn base_url_env_vars_are_unique_per_provider() {
        for spec in BUILTIN_PROVIDERS {
            let mut seen = HashSet::new();
            for var in spec.base_url_env {
                assert!(
                    seen.insert(*var),
                    "duplicate base-URL env var `{var}` on provider `{}`",
                    spec.id
                );
            }
        }
    }

    #[test]
    fn credentialed_providers_have_a_default_base_url() {
        for spec in BUILTIN_PROVIDERS {
            if spec.requires_api_key() && !spec.base_url_is_env_only() {
                assert!(
                    !spec.default_base_url.is_empty(),
                    "provider `{}` needs a default base URL",
                    spec.id
                );
            }
        }
    }

    #[test]
    fn azure_is_an_alias_of_azure_openai_responses() {
        let aliased = find_provider("azure").expect("alias resolves");
        assert_eq!(aliased.id, "azure-openai-responses");
        assert_eq!(canonical_provider_id("azure"), "azure-openai-responses");
        assert_eq!(canonical_provider_id("openai"), "openai");
        assert!(find_model_spec("azure", "gpt-5.4").is_some() || !aliased.models.is_empty());
        assert_eq!(
            api_key_env_vars("azure"),
            api_key_env_vars("azure-openai-responses")
        );
    }

    #[test]
    fn azure_openai_responses_has_its_own_api_family_and_deployment_catalog() {
        let spec = find_provider("azure-openai-responses").expect("azure provider");
        assert_eq!(spec.api, Api::AzureOpenAiResponses);
        assert_eq!(spec.api_key_env, &["AZURE_OPENAI_API_KEY"]);
        assert_eq!(spec.base_url_env, &["AZURE_OPENAI_BASE_URL"]);
        // No fixed host: the adapter resolves it from env / resource name.
        assert!(spec.default_base_url.is_empty());
        assert!(!spec.models.is_empty());
        assert!(spec
            .models
            .iter()
            .all(|m| m.context_window > 0 && m.max_output_tokens > 0));
        assert!(spec.pricing_for("gpt-4o").is_some());
    }

    #[test]
    fn openai_is_a_first_party_provider_on_the_responses_api() {
        let spec = find_provider("openai").expect("openai provider");
        assert_eq!(spec.api, Api::OpenAiResponses);
        assert_eq!(spec.api_key_env, &["OPENAI_API_KEY"]);
        assert_eq!(spec.base_url_env, &["OPENAI_BASE_URL"]);
        assert!(!spec.models.is_empty());
        assert!(
            spec.models.iter().all(|m| m.context_window > 0),
            "every responses model needs a context window"
        );
        // The Responses endpoint rejects tiny `max_output_tokens`; the
        // catalog must not advertise a cap below the clamp.
        assert!(spec
            .models
            .iter()
            .all(|m| m.max_output_tokens >= crate::providers::openai_responses::MIN_OUTPUT_TOKENS));
        // The whole point of the id: upstream's `openai` carries the
        // Responses catalogue, so `--provider openai --model gpt-5.4`
        // has to resolve here too. See
        // `scripts/parity/provider_catalog_diff.py`, which reports this
        // provider as `0 missing` only when the ids line up.
        assert!(
            spec.models.iter().any(|m| m.id == "gpt-5.4"),
            "gpt-5.4 must be selectable via `--model openai/gpt-5.4`"
        );
    }

    #[test]
    fn faux_needs_no_credential_and_no_base_url() {
        let faux = find_provider("faux").expect("faux is built in");
        assert!(!faux.requires_api_key());
        assert!(faux.default_base_url.is_empty());
        assert!(faux.base_url_env.is_empty());
        assert!(!faux.models.is_empty());
    }

    #[test]
    fn openai_compatible_family_is_present() {
        for id in [
            "ant-ling",
            "baseten",
            "cerebras",
            "deepseek",
            "fireworks",
            "groq",
            "huggingface",
            "moonshotai",
            "moonshotai-cn",
            "nvidia",
            "openrouter",
            "qwen-token-plan",
            "qwen-token-plan-cn",
            "qwen-token-plan-individual",
            "together",
            "xiaomi",
            "xiaomi-token-plan-ams",
            "xiaomi-token-plan-cn",
            "xiaomi-token-plan-sgp",
            "zai",
            "zai-coding-cn",
        ] {
            let spec = find_provider(id).unwrap_or_else(|| panic!("missing provider `{id}`"));
            assert_eq!(spec.api, Api::OpenAiChatCompletions, "provider `{id}`");
            assert!(spec.requires_api_key(), "provider `{id}`");
            assert!(!spec.models.is_empty(), "provider `{id}`");
        }
    }

    #[test]
    fn xai_reuses_the_responses_adapter_with_its_own_credential() {
        let spec = find_provider("xai").expect("xai provider");
        assert_eq!(spec.api, Api::OpenAiResponses);
        assert_eq!(spec.api_key_env, &["XAI_API_KEY"]);
        assert_eq!(spec.base_url_env, &["XAI_BASE_URL"]);
        assert_eq!(spec.default_base_url, "https://api.x.ai/v1");
        // xAI is its own host/credential, so it must not share OpenAI's.
        assert_ne!(
            spec.api_key_env,
            find_provider("openai").expect("openai").api_key_env
        );
        assert!(
            spec.models.iter().any(|m| m.id == "grok-4.6"),
            "grok-4.6 must be selectable via `--model xai/grok-4.6`"
        );
        assert!(spec.models.iter().all(|m| m.max_output_tokens > 0));
    }

    #[test]
    fn anthropic_protocol_gateways_reuse_the_messages_adapter() {
        // MiniMax and the Vercel AI Gateway speak the Anthropic Messages
        // wire protocol from their own host with their own credential, so
        // they map to `AnthropicMessages` without a dedicated adapter.
        for (id, base_url, key_env) in [
            (
                "minimax",
                "https://api.minimax.io/anthropic",
                "MINIMAX_API_KEY",
            ),
            (
                "minimax-cn",
                "https://api.minimaxi.com/anthropic",
                "MINIMAX_CN_API_KEY",
            ),
            (
                "vercel-ai-gateway",
                "https://ai-gateway.vercel.sh",
                "AI_GATEWAY_API_KEY",
            ),
        ] {
            let spec = find_provider(id).unwrap_or_else(|| panic!("missing provider `{id}`"));
            assert_eq!(spec.api, Api::AnthropicMessages, "provider `{id}`");
            assert_eq!(spec.default_base_url, base_url, "provider `{id}`");
            assert_eq!(spec.api_key_env, &[key_env], "provider `{id}`");
            assert!(!spec.models.is_empty(), "provider `{id}`");
            // None of them may fall back to Anthropic's own credential.
            assert_ne!(
                spec.api_key_env,
                find_provider("anthropic").expect("anthropic").api_key_env,
                "provider `{id}`"
            );
        }
        // The China host shares the global catalog, and the gateway ships a
        // curated slice of its 237-entry upstream catalog with real pricing.
        assert_eq!(
            find_provider("minimax-cn").expect("minimax-cn").models,
            find_provider("minimax").expect("minimax").models
        );
        let gateway = find_provider("vercel-ai-gateway").expect("vercel-ai-gateway");
        assert!(gateway.models.len() >= 10);
        assert!(gateway.pricing_for("anthropic/claude-sonnet-4.5").is_some());
    }

    #[test]
    fn token_plan_providers_share_one_catalog_per_vendor() {
        // The Qwen token plans reuse the Chat Completions adapter; the CN
        // host mirrors the Singapore catalog while the individual tier is a
        // documented subset of it.
        let sg = find_provider("qwen-token-plan").expect("qwen-token-plan");
        let cn = find_provider("qwen-token-plan-cn").expect("qwen-token-plan-cn");
        let individual =
            find_provider("qwen-token-plan-individual").expect("qwen-token-plan-individual");
        assert_eq!(sg.api, Api::OpenAiChatCompletions);
        assert_eq!(cn.api, Api::OpenAiChatCompletions);
        assert_eq!(individual.api, Api::OpenAiChatCompletions);
        assert_eq!(sg.models, cn.models);
        assert_ne!(individual.models, sg.models);
        assert!(individual.models.len() < sg.models.len());
        // Both tiers authenticate with the same credential env var.
        assert_eq!(sg.api_key_env, individual.api_key_env);
        assert_ne!(sg.api_key_env, cn.api_key_env);

        // The three Xiaomi token-plan hosts share both catalog and id set.
        let ams = find_provider("xiaomi-token-plan-ams").expect("xiaomi-token-plan-ams");
        let xcn = find_provider("xiaomi-token-plan-cn").expect("xiaomi-token-plan-cn");
        let sgp = find_provider("xiaomi-token-plan-sgp").expect("xiaomi-token-plan-sgp");
        assert_eq!(ams.models, xcn.models);
        assert_eq!(xcn.models, sgp.models);
        assert!(ams.models.iter().any(|m| m.id == "mimo-v2.5-pro"));
    }

    #[test]
    fn mistral_uses_its_own_adapter_family_and_catalog() {
        let spec = find_provider("mistral").expect("mistral provider");
        // Mistral is *not* OpenAI-compatible: it has its own API family
        // and its own adapter, and the adapter appends `/v1/chat/completions`
        // to the bare host (upstream builds the URL the same way).
        assert_eq!(spec.api, Api::MistralConversations);
        assert_eq!(spec.api_key_env, &["MISTRAL_API_KEY"]);
        assert_eq!(spec.base_url_env, &["MISTRAL_BASE_URL"]);
        assert_eq!(spec.default_base_url, "https://api.mistral.ai");
        assert!(!spec.default_base_url.ends_with("/v1"));
        // Catalog is the upstream generated snapshot in full (the hand
        // table used to carry 32 of these 40 rows).
        assert_eq!(spec.models.len(), 40);
        assert!(spec
            .models
            .iter()
            .all(|m| m.context_window > 0 && m.max_output_tokens > 0));
        let large = spec
            .pricing_for("mistral-large-latest")
            .expect("mistral-large-latest pricing");
        assert!((large.input_usd() - 0.5).abs() < 1e-9);
        assert!((large.output_usd() - 1.5).abs() < 1e-9);
        assert!((large.cache_read_usd() - 0.05).abs() < 1e-9);
        let codestral = spec
            .models
            .iter()
            .find(|m| m.id == "codestral-latest")
            .expect("codestral-latest");
        assert_eq!(codestral.context_window, 256_000);
        assert_eq!(codestral.max_output_tokens, 4_096);
    }

    #[test]
    fn lookup_helpers_fall_back_to_empty() {
        assert!(api_key_env_vars("nope").is_empty());
        assert!(base_url_env_vars("nope").is_empty());
        assert_eq!(default_base_url("nope"), None);
        assert_eq!(api_key_env_vars("deepseek"), &["DEEPSEEK_API_KEY"]);
        assert_eq!(
            default_base_url("deepseek"),
            Some("https://api.deepseek.com")
        );
    }

    #[test]
    fn provider_ids_iterates_the_table() {
        let ids: Vec<&str> = provider_ids().collect();
        assert_eq!(ids.len(), BUILTIN_PROVIDERS.len());
        assert_eq!(ids.first().copied(), Some("faux"));
    }

    #[test]
    fn google_models_declare_pricing() {
        let google = find_provider("google").expect("google is built in");

        let flash = google
            .pricing_for("gemini-2.5-flash")
            .expect("gemini-2.5-flash pricing");
        assert!((flash.input_usd() - 0.30).abs() < 1e-9);
        assert!((flash.output_usd() - 2.50).abs() < 1e-9);
        assert!(
            (flash.cache_read_usd() - 0.03).abs() < 1e-9,
            "upstream google.json publishes 0.03 cacheRead for gemini-2.5-flash"
        );
        assert!(flash.cache_write_micro_usd == 0);
        assert!(!flash.is_free());

        let pro = google
            .pricing_for("gemini-2.5-pro")
            .expect("gemini-2.5-pro pricing");
        assert!((pro.input_usd() - 1.25).abs() < 1e-9);
        assert!((pro.output_usd() - 10.0).abs() < 1e-9);
        assert!(
            (pro.cache_read_usd() - 0.125).abs() < 1e-9,
            "upstream google.json publishes 0.125 cacheRead for gemini-2.5-pro"
        );

        let lite = google
            .pricing_for("gemini-2.5-flash-lite")
            .expect("gemini-2.5-flash-lite pricing");
        assert!((lite.input_usd() - 0.10).abs() < 1e-9);
        assert!((lite.output_usd() - 0.40).abs() < 1e-9);

        assert_eq!(model_pricing("google", "gemini-2.5-flash"), Some(flash));
        assert_eq!(model_pricing("nope", "gemini-2.5-flash"), None);
        assert_eq!(model_pricing("google", "nope"), None);
        assert_eq!(google.pricing_for("gemini-3-pro"), None);
    }

    #[test]
    fn hand_written_catalogs_keep_their_upstream_rates() {
        // Ant Ling and DeepSeek are the two catalogs the upstream generator
        // hard-codes rather than deriving from models.dev, so their numbers
        // are stable enough to pin.
        let ant_ling = find_provider("ant-ling").expect("ant-ling provider");
        let flash = ant_ling
            .pricing_for("Ling-2.6-flash")
            .expect("Ling-2.6-flash pricing");
        assert!((flash.input_usd() - 0.01).abs() < 1e-9);
        assert!((flash.output_usd() - 0.02).abs() < 1e-9);
        let big = ant_ling
            .pricing_for("Ling-2.6-1T")
            .expect("Ling-2.6-1T pricing");
        assert!((big.input_usd() - 0.06).abs() < 1e-9);
        assert!((big.output_usd() - 0.25).abs() < 1e-9);
        assert_eq!(ant_ling.pricing_for("Ring-2.6-1T"), Some(big));

        let deepseek = find_provider("deepseek").expect("deepseek provider");
        let v41 = deepseek
            .pricing_for("deepseek-flash")
            .expect("deepseek-flash pricing");
        assert!((v41.input_usd() - 0.30).abs() < 1e-9);
        assert!((v41.output_usd() - 1.20).abs() < 1e-9);
        assert!((v41.cache_read_usd() - 0.006).abs() < 1e-9);
        let pro = deepseek
            .pricing_for("deepseek-v4-pro")
            .expect("deepseek-v4-pro pricing");
        assert!((pro.input_usd() - 1.32).abs() < 1e-9);
        assert!((pro.output_usd() - 3.96).abs() < 1e-9);
        assert!((pro.cache_read_usd() - 0.044).abs() < 1e-9);

        let pro_spec = deepseek
            .models
            .iter()
            .find(|m| m.id == "deepseek-v4-pro")
            .expect("deepseek-v4-pro model");
        assert_eq!(pro_spec.context_window, 1_000_000);
        assert_eq!(pro_spec.max_output_tokens, 384_000);
    }

    #[test]
    fn priced_models_have_positive_input_and_output_rates() {
        for spec in BUILTIN_PROVIDERS {
            for model in spec.models {
                if let Some(pricing) = model.pricing {
                    assert!(pricing.input_micro_usd > 0, "{}/{}", spec.id, model.id);
                    assert!(pricing.output_micro_usd > 0, "{}/{}", spec.id, model.id);
                }
            }
        }
    }

    /// A transcription of upstream's `calculateCost` is only useful if it
    /// is *checkable*, so these pin the arithmetic against real catalog
    /// rows rather than a synthetic rate table.
    mod usage_cost {
        use super::usage_cost;
        use pi_protocol::{Model, ProviderId, Usage};

        /// Fail loudly when a catalog row moves. A silently-unpriced model
        /// returns a zeroed cost, which reads as "this turn was free"
        /// rather than "this test is pointing at nothing".
        fn priced(provider: &str, id: &str) -> Model {
            assert!(
                super::model_pricing(provider, id).is_some(),
                "no pricing for {provider}/{id}; the catalog row moved or was renamed"
            );
            model(provider, id)
        }

        fn model(provider: &str, id: &str) -> Model {
            Model {
                provider: ProviderId::new(provider),
                id: id.to_string(),
                api: pi_protocol::Api::Faux,
                label: None,
                context_window: 0,
                max_output_tokens: 0,
            }
        }

        fn approx(actual: f64, expected: f64) -> bool {
            (actual - expected).abs() < 1e-9
        }

        #[test]
        fn each_component_is_priced_at_its_own_rate() {
            // gpt-4o-mini on `openai`: $0.15 in / $0.60 out / $0.075
            // cache-read per 1M.
            let usage = Usage {
                input: 1_000_000,
                output: 1_000_000,
                cache_read: 1_000_000,
                total: 3_000_000,
                ..Usage::default()
            };
            let cost = usage_cost(&priced("openai", "gpt-4o-mini"), &usage);
            assert!(approx(cost.input, 0.15), "{cost:?}");
            assert!(approx(cost.output, 0.60), "{cost:?}");
            assert!(approx(cost.cache_read, 0.075), "{cost:?}");
            assert!(approx(cost.total, 0.825), "{cost:?}");
        }

        #[test]
        fn a_one_hour_cache_write_is_billed_at_twice_the_input_rate() {
            // claude-haiku-4-5: $1.00 in / $5.00 out / $0.10 read /
            // $1.25 cache-write per 1M. Upstream splits cacheWrite by
            // cacheWrite1h for exactly this multiplier (`models.ts:903`),
            // so a port that ignored the split would under-bill the long
            // writes by $0.75 per million here.
            let usage = Usage {
                cache_write: 1_000_000,
                cache_write_1h: Some(400_000),
                ..Usage::default()
            };
            let cost = usage_cost(&priced("anthropic", "claude-haiku-4-5"), &usage);
            // 600k short writes at $1.25/M = $0.75; 400k long writes at
            // 2 x $1.00/M = $0.80.
            assert!(approx(cost.cache_write, 1.55), "{cost:?}");
            assert!(approx(cost.total, 1.55), "{cost:?}");
        }

        #[test]
        fn a_short_write_only_session_is_billed_at_the_cache_write_rate() {
            let usage = Usage {
                cache_write: 1_000_000,
                cache_write_1h: Some(0),
                ..Usage::default()
            };
            let cost = usage_cost(&priced("anthropic", "claude-haiku-4-5"), &usage);
            assert!(approx(cost.cache_write, 1.25), "{cost:?}");
        }

        #[test]
        fn a_model_with_no_published_rate_costs_nothing_rather_than_a_guess() {
            let usage = Usage {
                input: 1_000_000,
                output: 1_000_000,
                total: 2_000_000,
                ..Usage::default()
            };
            assert_eq!(
                usage_cost(&model("openai", "definitely-not-a-model"), &usage),
                pi_protocol::UsageCost::default()
            );
            assert_eq!(
                usage_cost(&model("not-a-provider", "gpt-4o-mini"), &usage),
                pi_protocol::UsageCost::default()
            );
        }
    }

    #[test]
    fn model_reasoning_reports_the_recorded_flag() {
        // `deepseek-v4-flash` is the case the id heuristic gets wrong: its id
        // carries no `o3` / `gpt-5` / `thinking` token, yet the vendor catalog
        // records it as a reasoning model.
        assert_eq!(model_reasoning("deepseek", "deepseek-v4-flash"), Some(true));
        assert_eq!(model_reasoning("deepseek", "deepseek-v4-pro"), Some(true));
        assert_eq!(model_reasoning("deepseek", "deepseek-flash"), Some(true));
        // Ant Ling's models are recorded as non-reasoning.
        assert_eq!(model_reasoning("ant-ling", "Ling-2.6-flash"), Some(false));
        // The OpenAI Responses catalog records the reasoning ids too.
        assert_eq!(model_reasoning("openai", "gpt-5"), Some(true));
    }

    #[test]
    fn model_reasoning_is_none_for_unrecorded_entries() {
        // `deepseek-chat` is a Rust-only legacy entry with no vendored
        // counterpart, so no flag is recorded and the heuristic decides.
        assert_eq!(model_reasoning("deepseek", "deepseek-chat"), None);
        assert_eq!(model_reasoning("deepseek", "no-such-model"), None);
        assert_eq!(model_reasoning("no-such-provider", "gpt-5"), None);
    }
}
