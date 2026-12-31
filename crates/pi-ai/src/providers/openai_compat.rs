//! Per-provider quirks of the OpenAI Chat Completions wire format.
//!
//! The OpenAI Chat Completions API is a family of near-clones rather than a
//! single standard, and the vendors disagree on three points that this port
//! has to get right or the request is rejected outright:
//!
//! * **the system-prompt role** — OpenAI's reasoning models (`o1`, `o3`,
//!   `gpt-5`) take `developer`, not `system`, and answer `400` to the old
//!   spelling;
//! * **the output-token field** — the same models reject `max_tokens` in
//!   favour of `max_completion_tokens`;
//! * **response retention** — OpenAI stores a response for 30 days unless the
//!   request says `store: false`.
//!
//! Upstream resolves all three with [`OpenAiCompat::detect`], called per
//! request from the model descriptor and the host
//! (`packages/ai/src/api/openai-completions.ts:1580-1670`). It keys off
//! *either* the provider id *or* a substring of the base URL, so a user who
//! points `OPENAI_BASE_URL` at a mirror gets the mirror's rules without
//! registering anything.
//!
//! [`OpenAiCompat`] here covers the three fields above; [`CompletionsCompat`]
//! resolves the rest of upstream's compat object the request builder needs
//! (thinking format, reasoning effort, cache control, session affinity),
//! with the model's catalog `compat` overriding the auto-detection.

/// Which spelling of the output-token limit a provider accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MaxTokensField {
    /// `max_tokens` — the original field, still the only one DeepSeek,
    /// Moonshot, Together, Z.AI, NVIDIA, Ant Ling and the Cloudflare
    /// gateway accept.
    MaxTokens,
    /// `max_completion_tokens` — what OpenAI's reasoning models require.
    #[default]
    MaxCompletionTokens,
}

/// The three request-shape quirks, resolved for one provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenAiCompat {
    /// Send `store: false` so the vendor does not retain the response.
    /// False on the endpoints that reject the field outright.
    pub supports_store: bool,
    /// The system prompt may be sent as a `developer` message.
    pub supports_developer_role: bool,
    /// Field name for the output-token limit.
    pub max_tokens_field: MaxTokensField,
}

impl OpenAiCompat {
    /// Resolve the quirks from the provider id and the host, mirroring
    /// upstream's `detectCompat`.
    ///
    /// Both inputs are checked because upstream checks both: the id covers a
    /// registered provider, and the URL covers a base-URL override that
    /// points at a vendor without a registry entry.
    pub fn detect(provider: &str, base_url: &str, model_id: &str) -> Self {
        let non_standard = is_non_standard(provider, base_url);
        let openrouter = provider == "openrouter" || base_url.contains("openrouter.ai");
        // Upstream only grants the `developer` role to the two OpenRouter
        // families that speak OpenAI's own dialect; every other OpenRouter
        // model is fronted by a vendor that expects `system`.
        let openrouter_openai_dialect =
            openrouter && (model_id.starts_with("anthropic/") || model_id.starts_with("openai/"));
        Self {
            supports_store: !non_standard,
            supports_developer_role: openrouter_openai_dialect || (!non_standard && !openrouter),
            max_tokens_field: if uses_max_tokens(provider, base_url) {
                MaxTokensField::MaxTokens
            } else {
                MaxTokensField::MaxCompletionTokens
            },
        }
    }
}

/// Endpoints that predate — or reject — the OpenAI defaults.
fn is_non_standard(provider: &str, base_url: &str) -> bool {
    let lower = base_url.to_ascii_lowercase();
    provider == "nvidia"
        || base_url.contains("integrate.api.nvidia.com")
        || provider == "cerebras"
        || base_url.contains("cerebras.ai")
        || provider == "xai"
        || base_url.contains("api.x.ai")
        || is_together(provider, base_url)
        || base_url.contains("chutes.ai")
        || provider == "deepseek"
        || lower.contains("deepseek.com")
        || is_zai(provider, base_url)
        || provider == "moonshotai"
        || provider == "moonshotai-cn"
        || base_url.contains("api.moonshot.")
        || provider == "opencode"
        || base_url.contains("opencode.ai")
        || provider == "cloudflare-workers-ai"
        || base_url.contains("api.cloudflare.com")
        || provider == "cloudflare-ai-gateway"
        || base_url.contains("gateway.ai.cloudflare.com")
        || provider == "ant-ling"
        || base_url.contains("api.ant-ling.com")
}

/// Endpoints that only understand the original `max_tokens` spelling.
fn uses_max_tokens(provider: &str, base_url: &str) -> bool {
    let lower = base_url.to_ascii_lowercase();
    base_url.contains("chutes.ai")
        || provider == "deepseek"
        || lower.contains("deepseek.com")
        || provider == "moonshotai"
        || provider == "moonshotai-cn"
        || base_url.contains("api.moonshot.")
        || provider == "cloudflare-ai-gateway"
        || base_url.contains("gateway.ai.cloudflare.com")
        || is_together(provider, base_url)
        || provider == "nvidia"
        || base_url.contains("integrate.api.nvidia.com")
        || provider == "ant-ling"
        || base_url.contains("api.ant-ling.com")
        || is_zai(provider, base_url)
}

fn is_together(provider: &str, base_url: &str) -> bool {
    provider == "together"
        || base_url.contains("api.together.ai")
        || base_url.contains("api.together.xyz")
}

fn is_zai(provider: &str, base_url: &str) -> bool {
    provider == "zai"
        || provider == "zai-coding-cn"
        || base_url.contains("api.z.ai")
        || base_url.contains("open.bigmodel.cn")
}

/// Upstream's full resolved completions compat (`getCompat`): the URL /
/// provider auto-detection of `detectCompat`, overridden by the model's
/// `compat` object from the catalog or `models.json`.
///
/// Not ported (no behavioural effect for the registered providers, or no
/// Rust input to drive them): grammar tools, strict mode, mid-conversation
/// system messages / tool additions, OpenRouter / Vercel routing objects,
/// `vllmPriority`, `zaiToolStream`.
#[derive(Debug, Clone)]
pub struct CompletionsCompat {
    /// The three request-shape quirks, after `compat` overrides.
    pub base: OpenAiCompat,
    /// `supportsReasoningEffort`.
    pub supports_reasoning_effort: bool,
    /// `thinkingFormat`.
    pub thinking_format: crate::reasoning::ThinkingFormat,
    /// `requiresThinkingAsText`.
    pub requires_thinking_as_text: bool,
    /// `requiresReasoningContentOnAssistantMessages`.
    pub requires_reasoning_content_on_assistant_messages: bool,
    /// `requiresAssistantAfterToolResult`.
    pub requires_assistant_after_tool_result: bool,
    /// `requiresToolResultName`.
    pub requires_tool_result_name: bool,
    /// `cacheControlFormat === "anthropic"`.
    pub anthropic_cache_control: bool,
    /// `sendSessionAffinityHeaders`.
    pub send_session_affinity_headers: bool,
    /// `sessionAffinityFormat`.
    pub session_affinity_format: crate::cache::SessionAffinityFormat,
    /// `supportsLongCacheRetention`.
    pub supports_long_cache_retention: bool,
    /// `supportsUsageInStreaming`.
    pub supports_usage_in_streaming: bool,
    /// `thinkingTokenBudgetField` (or `supportsThinkingTokenBudget`).
    pub thinking_token_budget_field: Option<String>,
    /// `chatTemplateKwargs`.
    pub chat_template_kwargs: Option<serde_json::Map<String, serde_json::Value>>,
    /// `chatTemplateArgs`.
    pub chat_template_args: Option<serde_json::Map<String, serde_json::Value>>,
    /// The `opencode-go` provider, which streams `reasoning` but takes
    /// `reasoning_content` back.
    pub opencode_go: bool,
}

impl CompletionsCompat {
    /// Resolve for one request (upstream `getCompat(model)`).
    pub fn resolve(
        provider: &str,
        base_url: &str,
        model_id: &str,
        meta: &crate::model_meta::ModelMeta,
    ) -> Self {
        use crate::cache::SessionAffinityFormat;
        use crate::reasoning::ThinkingFormat;

        let detected = OpenAiCompat::detect(provider, base_url, model_id);
        let zai = is_zai(provider, base_url);
        let together = is_together(provider, base_url);
        let moonshot = provider == "moonshotai"
            || provider == "moonshotai-cn"
            || base_url.contains("api.moonshot.");
        let openrouter = crate::cache::is_openrouter(provider, base_url);
        let workers_ai =
            provider == "cloudflare-workers-ai" || base_url.contains("api.cloudflare.com");
        let ai_gateway =
            provider == "cloudflare-ai-gateway" || base_url.contains("gateway.ai.cloudflare.com");
        let nvidia = provider == "nvidia" || base_url.contains("integrate.api.nvidia.com");
        let ant_ling = provider == "ant-ling" || base_url.contains("api.ant-ling.com");
        let deepseek =
            provider == "deepseek" || base_url.to_ascii_lowercase().contains("deepseek.com");
        let grok = provider == "xai" || base_url.contains("api.x.ai");

        let flag = |key: &str, default: bool| meta.compat_bool(key).unwrap_or(default);
        let detected_format = if deepseek {
            ThinkingFormat::DeepSeek
        } else if zai {
            ThinkingFormat::Zai
        } else if together {
            ThinkingFormat::Together
        } else if ant_ling {
            ThinkingFormat::AntLing
        } else if openrouter {
            ThinkingFormat::OpenRouter
        } else {
            ThinkingFormat::OpenAi
        };
        let max_tokens_field = match meta.compat_str("maxTokensField") {
            Some("max_tokens") => MaxTokensField::MaxTokens,
            Some("max_completion_tokens") => MaxTokensField::MaxCompletionTokens,
            _ => detected.max_tokens_field,
        };
        let object = |key: &str| meta.compat_value(key).and_then(|v| v.as_object()).cloned();
        Self {
            base: OpenAiCompat {
                supports_store: flag("supportsStore", detected.supports_store),
                supports_developer_role: flag(
                    "supportsDeveloperRole",
                    detected.supports_developer_role,
                ),
                max_tokens_field,
            },
            supports_reasoning_effort: flag(
                "supportsReasoningEffort",
                !grok && !zai && !moonshot && !together && !ai_gateway && !nvidia && !ant_ling,
            ),
            thinking_format: meta
                .compat_str("thinkingFormat")
                .and_then(ThinkingFormat::parse)
                .unwrap_or(detected_format),
            requires_thinking_as_text: flag("requiresThinkingAsText", false),
            requires_reasoning_content_on_assistant_messages: flag(
                "requiresReasoningContentOnAssistantMessages",
                deepseek,
            ),
            requires_assistant_after_tool_result: flag("requiresAssistantAfterToolResult", false),
            requires_tool_result_name: flag("requiresToolResultName", false),
            anthropic_cache_control: match meta.compat_str("cacheControlFormat") {
                Some(format) => format == "anthropic",
                None => provider == "openrouter" && model_id.starts_with("anthropic/"),
            },
            send_session_affinity_headers: flag("sendSessionAffinityHeaders", openrouter),
            session_affinity_format: meta
                .compat_str("sessionAffinityFormat")
                .and_then(SessionAffinityFormat::parse)
                .unwrap_or(if openrouter {
                    SessionAffinityFormat::OpenRouter
                } else {
                    SessionAffinityFormat::OpenAi
                }),
            supports_long_cache_retention: flag(
                "supportsLongCacheRetention",
                !(together || workers_ai || ai_gateway || nvidia || ant_ling),
            ),
            supports_usage_in_streaming: flag("supportsUsageInStreaming", true),
            thinking_token_budget_field: meta
                .compat_str("thinkingTokenBudgetField")
                .map(str::to_string)
                .or_else(|| {
                    (meta.compat_bool("supportsThinkingTokenBudget") == Some(true))
                        .then(|| "thinking_token_budget".to_string())
                }),
            chat_template_kwargs: object("chatTemplateKwargs"),
            chat_template_args: object("chatTemplateArgs"),
            opencode_go: provider == "opencode-go",
        }
    }

    /// The compat inputs [`crate::reasoning::apply_completions_reasoning`]
    /// reads.
    pub fn reasoning_compat(&self) -> crate::reasoning::CompletionsReasoningCompat<'_> {
        crate::reasoning::CompletionsReasoningCompat {
            thinking_format: self.thinking_format,
            supports_reasoning_effort: self.supports_reasoning_effort,
            thinking_token_budget_field: self.thinking_token_budget_field.as_deref(),
            chat_template_kwargs: self.chat_template_kwargs.as_ref(),
            chat_template_args: self.chat_template_args.as_ref(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPENAI: &str = "https://api.openai.com/v1";
    const OPENROUTER: &str = "https://openrouter.ai/api/v1";

    #[test]
    fn openai_gets_the_modern_spelling_of_everything() {
        let compat = OpenAiCompat::detect("openai", OPENAI, "gpt-5");
        assert!(compat.supports_store);
        assert!(compat.supports_developer_role);
        assert_eq!(compat.max_tokens_field, MaxTokensField::MaxCompletionTokens);
    }

    #[test]
    fn an_unknown_host_is_treated_as_openai() {
        // `OPENAI_BASE_URL` pointed at a local mirror: upstream applies the
        // OpenAI rules because nothing in the URL says otherwise.
        let compat = OpenAiCompat::detect("openai", "http://localhost:8000/v1", "gpt-4o");
        assert!(compat.supports_developer_role);
        assert!(compat.supports_store);
    }

    #[test]
    fn vendors_that_only_know_max_tokens_are_detected_by_id_and_by_url() {
        for (provider, url) in [
            ("deepseek", "https://api.deepseek.com"),
            ("together", "https://api.together.xyz/v1"),
            ("moonshotai", "https://api.moonshot.cn/v1"),
            ("ant-ling", "https://api.ant-ling.com/v1"),
            ("nvidia", "https://integrate.api.nvidia.com/v1"),
        ] {
            let compat = OpenAiCompat::detect(provider, url, "some-model");
            assert_eq!(
                compat.max_tokens_field,
                MaxTokensField::MaxTokens,
                "{provider} must keep max_tokens"
            );
            assert!(!compat.supports_store, "{provider} must not be sent store");
            assert!(
                !compat.supports_developer_role,
                "{provider} has no developer role"
            );
        }
    }

    #[test]
    fn a_deepseek_base_url_override_is_detected_without_the_provider_id() {
        // The provider is registered as something else but points at
        // DeepSeek's host; upstream checks the URL for exactly this.
        let compat = OpenAiCompat::detect("openai", "https://api.deepseek.com/v1", "deepseek-chat");
        assert_eq!(compat.max_tokens_field, MaxTokensField::MaxTokens);
        assert!(!compat.supports_store);
    }

    #[test]
    fn openrouter_grants_the_developer_role_only_to_its_openai_dialect_models() {
        let anthropic = OpenAiCompat::detect("openrouter", OPENROUTER, "anthropic/claude-sonnet-4");
        assert!(anthropic.supports_developer_role);
        assert_eq!(
            anthropic.max_tokens_field,
            MaxTokensField::MaxCompletionTokens
        );

        let openai = OpenAiCompat::detect("openrouter", OPENROUTER, "openai/gpt-5");
        assert!(openai.supports_developer_role);

        // Everything else is fronted by a vendor that expects `system`.
        let other = OpenAiCompat::detect("openrouter", OPENROUTER, "meta-llama/llama-4");
        assert!(!other.supports_developer_role);
        // OpenRouter is not on the non-standard list, so it still stores.
        assert!(other.supports_store);
    }

    #[test]
    fn an_openrouter_base_url_override_is_detected_without_the_provider_id() {
        let compat = OpenAiCompat::detect("openai", OPENROUTER, "anthropic/claude-sonnet-4");
        assert!(compat.supports_developer_role);
    }
}
