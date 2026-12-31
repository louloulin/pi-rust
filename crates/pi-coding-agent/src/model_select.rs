//! Choosing the model to start on when the user named none.
//!
//! Upstream keeps this in `findInitialModel`
//! (`packages/coding-agent/src/core/model-resolver.ts:618-702`): a saved
//! default when one is configured and authenticated, then the first entry of
//! `defaultModelPerProvider` that is, then the first available model, and
//! `undefined` when nothing is reachable.
//!
//! The two entry points differ only in what "reachable" means. The binary asks
//! its router ([`crate::provider::ProviderRouter::require`]), because the
//! router is what will actually carry the request — it knows about `--api-key`
//! and about providers discovered from `models-store.json`. The TUI driver asks
//! the credential store, the same test `/model` greys entries out with. Both
//! share the ladder below so the two cannot drift.

use pi_ai::models::Models;
use pi_protocol::{Api, Model, ProviderId};

/// Default model ids per provider, in upstream `defaultModelPerProvider` order
/// (`model-resolver.ts:20-61`).
///
/// The order *is* the policy: [`select_default_model`] walks it and takes the
/// first entry that is both in the catalogue and reachable, so an earlier row
/// wins. Rows for providers this build does not ship are kept so the order
/// stays directly comparable to upstream and a future provider lands in the
/// right place.
pub const DEFAULT_MODEL_PER_PROVIDER: &[(&str, &str)] = &[
    ("amazon-bedrock", "us.anthropic.claude-opus-4-6-v1"),
    ("ant-ling", "Ring-2.6-1T"),
    ("anthropic", "claude-opus-4-8"),
    ("openai", "gpt-5.5"),
    // Upstream v1.3.0 keys this row `azure`; the port's canonical provider id
    // is `azure-openai-responses` (`azure` is an alias in
    // `pi_ai::providers::registry::PROVIDER_ID_ALIASES`).
    ("azure-openai-responses", "gpt-5.4"),
    ("openai-codex", "gpt-6.1-sol"),
    ("radius", "balanced"),
    ("nvidia", "nvidia/nemotron-3-ultra-550b-a55b"),
    ("deepseek", "deepseek-v4-pro"),
    ("google", "gemini-3.1-pro-preview"),
    ("google-vertex", "gemini-3.1-pro-preview"),
    ("github-copilot", "gpt-5.4"),
    ("openrouter", "moonshotai/kimi-k2.6"),
    ("vercel-ai-gateway", "zai/glm-5.1"),
    ("xai", "grok-4.7"),
    ("groq", "openai/gpt-oss-120b"),
    ("cerebras", "gpt-oss-120b"),
    ("zai", "glm-5.3"),
    ("zai-coding-cn", "glm-5.3"),
    ("mistral", "devstral-medium-latest"),
    ("minimax", "MiniMax-M2.7"),
    ("minimax-cn", "MiniMax-M2.7"),
    ("moonshotai", "kimi-k2.6"),
    ("moonshotai-cn", "kimi-k2.6"),
    ("huggingface", "moonshotai/Kimi-K2.6"),
    ("fireworks", "accounts/fireworks/models/kimi-k3"),
    ("together", "moonshotai/Kimi-K3"),
    ("baseten", "zai-org/GLM-5.2"),
    ("opencode", "kimi-k2.6"),
    ("opencode-go", "kimi-k3"),
    ("kimi-coding", "kimi-for-coding"),
    ("meta", "muse-spark-1.3"),
    ("cloudflare-workers-ai", "@cf/moonshotai/kimi-k2.6"),
    (
        "cloudflare-ai-gateway",
        "workers-ai/@cf/moonshotai/kimi-k2.6",
    ),
    ("qwen-token-plan", "qwen3.7-max"),
    ("qwen-token-plan-cn", "qwen3.7-max"),
    ("qwen-token-plan-individual", "qwen3.8-max"),
    ("xiaomi", "mimo-v2.5-pro"),
    ("xiaomi-token-plan-cn", "mimo-v2.5-pro"),
    ("xiaomi-token-plan-ams", "mimo-v2.5-pro"),
    ("xiaomi-token-plan-sgp", "mimo-v2.5-pro"),
];

/// The model the user last selected, when `settings.json` records both halves
/// *and* the catalogue still knows the id.
///
/// Reachability is the caller's check: a saved default whose provider lost its
/// credential must not be honoured. Upstream guards the same way with
/// `modelRuntime.hasConfiguredAuth` (`model-resolver.ts:679`).
pub fn saved_default_model(models: &Models) -> Option<Model> {
    let (provider, id) = crate::config::load_default_model_default()?;
    models.get_model(&ProviderId::new(&provider), &id).cloned()
}

/// Pick the starting model.
///
/// `saved_default` is the model `settings.json` records, already resolved
/// against the catalogue ([`saved_default_model`]); it is a parameter rather
/// than a lookup so the decision stays a pure function of its inputs and can be
/// tested without touching the developer's real settings file.
///
/// `is_reachable` is the caller's authority on whether a request would work.
/// The ladder is upstream's, in order:
///
/// 1. the saved default, when configured and reachable;
/// 2. the first [`DEFAULT_MODEL_PER_PROVIDER`] entry that is;
/// 3. the first reachable model in the catalogue — sorted, so the answer is
///    reproducible and matches `/model`'s order (a `HashMap` has no order);
/// 4. [`faux_model`], which needs no credential, so print mode and offline use
///    still boot.
///
/// Before this existed the binary preferred `faux` outright, so a bare
/// `pi --print "…"` answered from the deterministic test double instead of the
/// provider the user was logged into.
pub fn select_default_model(
    models: &Models,
    saved_default: Option<Model>,
    is_reachable: &dyn Fn(&Model) -> bool,
) -> Model {
    try_select_default_model(models, saved_default, is_reachable).unwrap_or_else(faux_model)
}

/// Steps 1–3 of [`select_default_model`] without the `faux` fallback:
/// `None` when no catalogue model is reachable. Non-interactive modes use
/// this to fail like upstream (`No models available`) instead of silently
/// answering from the test double.
pub fn try_select_default_model(
    models: &Models,
    saved_default: Option<Model>,
    is_reachable: &dyn Fn(&Model) -> bool,
) -> Option<Model> {
    if let Some(model) = saved_default {
        if is_reachable(&model) {
            return Some(model);
        }
    }
    for (provider, id) in DEFAULT_MODEL_PER_PROVIDER {
        let Some(model) = models.get_model(&ProviderId::new(*provider), id) else {
            continue;
        };
        if is_reachable(model) {
            return Some(model.clone());
        }
    }
    let mut catalog: Vec<(ProviderId, Model)> = models
        .iter()
        .map(|(provider, model)| (provider.clone(), model.clone()))
        .collect();
    catalog.sort_by(|a, b| (a.0.to_string(), &a.1.id).cmp(&(b.0.to_string(), &b.1.id)));
    for (_, model) in catalog {
        if is_reachable(&model) {
            return Some(model);
        }
    }
    None
}

/// The `faux` test double. It needs no credential, which is what makes it the
/// ladder's last resort; explicit `--model faux/faux-model` reaches it too.
pub fn faux_model() -> Model {
    Model {
        provider: ProviderId::new("faux"),
        id: "faux-model".into(),
        api: Api::Faux,
        label: Some("Faux test model".into()),
        context_window: 8192,
        max_output_tokens: 1024,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(provider: &str, id: &str) -> Model {
        Model {
            provider: ProviderId::new(provider),
            id: id.into(),
            api: Api::Faux,
            label: None,
            context_window: 1_000,
            max_output_tokens: 100,
        }
    }

    fn catalog(entries: &[(&str, &str)]) -> Models {
        let mut models = Models::new();
        for (provider, id) in entries {
            let mut per_provider = models
                .iter()
                .filter(|(existing, _)| existing.0 == *provider)
                .map(|(_, entry)| entry.clone())
                .collect::<Vec<_>>();
            per_provider.push(model(provider, id));
            models.set_provider(ProviderId::new(*provider), per_provider);
        }
        models
    }

    #[test]
    fn the_table_order_decides_between_two_reachable_providers() {
        // `minimax` and `minimax-cn` both declare `MiniMax-M2.7`; the table
        // lists the global host first, so it wins when both are reachable.
        let models = catalog(&[("minimax-cn", "MiniMax-M2.7"), ("minimax", "MiniMax-M2.7")]);
        let picked = select_default_model(&models, None, &|_| true);
        assert_eq!(picked.provider.0, "minimax");
    }

    #[test]
    fn an_unreachable_earlier_provider_falls_through_to_the_next() {
        let models = catalog(&[("minimax-cn", "MiniMax-M2.7"), ("minimax", "MiniMax-M2.7")]);
        let picked = select_default_model(&models, None, &|m| m.provider.0 != "minimax");
        assert_eq!(picked.provider.0, "minimax-cn");
        assert_eq!(picked.id, "MiniMax-M2.7");
    }

    #[test]
    fn providers_outside_the_table_still_win_over_faux() {
        // `lumos` is a discovered provider with no table row, so it is only
        // reachable through the sorted-catalogue step — which must beat the
        // `faux` fallback.
        let models = catalog(&[("lumos", "deepseek-v4.1-flash")]);
        let picked = select_default_model(&models, None, &|m| m.provider.0 == "lumos");
        assert_eq!(picked.provider.0, "lumos");
    }

    #[test]
    fn nothing_reachable_falls_back_to_faux() {
        let models = catalog(&[("lumos", "deepseek-v4.1-flash")]);
        let picked = select_default_model(&models, None, &|_| false);
        assert_eq!(picked.provider.0, "faux");
        assert_eq!(picked.api, Api::Faux);
    }

    #[test]
    fn the_sorted_catalogue_step_is_deterministic() {
        // Two non-table providers, inserted in the order that would make a
        // `HashMap` walk disagree with the sorted one.
        let models = catalog(&[("zeta", "m"), ("alpha", "m")]);
        let picked = select_default_model(&models, None, &|_| true);
        assert_eq!(picked.provider.0, "alpha");
    }

    #[test]
    fn a_reachable_saved_default_beats_the_table() {
        // `opencode-go` sits late in the table; a saved default pointing at it
        // must still win.
        let models = catalog(&[("minimax-cn", "MiniMax-M2.7"), ("opencode-go", "kimi-k2.6")]);
        let saved = models
            .get_model(&ProviderId::new("opencode-go"), "kimi-k2.6")
            .cloned();
        let picked = select_default_model(&models, saved, &|_| true);
        assert_eq!(picked.provider.0, "opencode-go");
    }

    #[test]
    fn an_unreachable_saved_default_is_ignored() {
        let models = catalog(&[("minimax-cn", "MiniMax-M2.7"), ("opencode-go", "kimi-k2.6")]);
        let saved = models
            .get_model(&ProviderId::new("opencode-go"), "kimi-k2.6")
            .cloned();
        let picked = select_default_model(&models, saved, &|m| m.provider.0 != "opencode-go");
        assert_eq!(picked.provider.0, "minimax-cn");
    }
}
