//! GENERATED FILE - do not edit by hand.
//!
//! Regenerate with `python3 pi-rust/scripts/parity/generate_model_catalog.py`
//! (add `--check` to fail instead of rewriting when the module is stale).
//! Source of truth: the `classifier:<id>` rows of
//! `packages/ai/src/providers/data/*.json` (upstream's `CLASSIFIER_MODELS`),
//! plus the per-provider metadata in `packages/ai/src/providers/*.ts`.
//!
//! Classifier count: 40 across 6 providers.

use super::catalog::{ClassifierModelSpec, ClassifierProviderSpec, ClassifierTierSpec};
use super::types::KnownClassifierApi;

pub(crate) const CLASSIFIER_PROVIDERS: &[ClassifierProviderSpec] = &[
    ClassifierProviderSpec {
        id: "cloudflare-workers-ai",
        display_name: "cloudflare-workers-ai",
        api_key_env: &[],
        models: &[
            ClassifierModelSpec::new(
                "@cf/cloudflare/clef",
                "Clef",
                KnownClassifierApi::CloudflareWorkersAiSystemOne,
                "https://api.cloudflare.com/client/v4/accounts/{CLOUDFLARE_ACCOUNT_ID}/ai",
                65536,
            )
            .with_rates(0.24, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "@cf/cloudflare/clef-flash",
                "Clef Flash",
                KnownClassifierApi::CloudflareWorkersAiSystemOne,
                "https://api.cloudflare.com/client/v4/accounts/{CLOUDFLARE_ACCOUNT_ID}/ai",
                65536,
            )
            .with_rates(0.09, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "typesafe/jev",
                "Jev",
                KnownClassifierApi::CloudflareWorkersAiSystemOne,
                "https://api.cloudflare.com/client/v4/accounts/{CLOUDFLARE_ACCOUNT_ID}/ai",
                32000,
            )
            .with_rates(0.0, 0.0, 0.0, 0.0),
        ],
    },
    ClassifierProviderSpec {
        id: "openai",
        display_name: "openai",
        api_key_env: &[],
        models: &[ClassifierModelSpec::new(
            "gpt-6-luna",
            "GPT-6 Luna",
            KnownClassifierApi::OpenAiDecisions,
            "https://api.openai.com/v1",
            922000,
        )
        .with_rates(0.1, 0.0, 0.0, 0.0)
        .with_image_input()
        .with_tiers(&[ClassifierTierSpec {
            input_tokens_above: 272000,
            rates: [0.2, 0.0, 0.0, 0.0],
        }])],
    },
    ClassifierProviderSpec {
        id: "opencode",
        display_name: "opencode",
        api_key_env: &[],
        models: &[
            ClassifierModelSpec::new(
                "jev-1.13",
                "Jev 1.13",
                KnownClassifierApi::TypesafeSystemOne,
                "https://opencode.ai/inference/v1",
                32000,
            )
            .with_rates(0.042, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "jev-1.13-free",
                "Jev 1.13 Free",
                KnownClassifierApi::TypesafeSystemOne,
                "https://opencode.ai/inference/v1",
                32000,
            )
            .with_rates(0.0, 0.0, 0.0, 0.0),
        ],
    },
    ClassifierProviderSpec {
        id: "openrouter",
        display_name: "openrouter",
        api_key_env: &[],
        models: &[
            ClassifierModelSpec::new(
                "cloudflare/clef",
                "Cloudflare: Clef",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                16384,
            )
            .with_rates(0.042, 0.0, 0.0, 0.0)
            .with_image_input(),
            ClassifierModelSpec::new(
                "cloudflare/clef-flash",
                "Cloudflare: Clef Flash",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                16384,
            )
            .with_rates(0.021, 0.0, 0.0, 0.0)
            .with_image_input(),
            ClassifierModelSpec::new(
                "cloudflare/clef-omni",
                "Cloudflare: Clef Omni",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                65536,
            )
            .with_rates(0.15, 0.0, 0.0, 0.0)
            .with_image_input(),
            ClassifierModelSpec::new(
                "inception/mercury-decide",
                "Inception: Mercury Decide",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                65536,
            )
            .with_rates(0.02, 0.0, 0.0, 0.0)
            .with_image_input(),
            ClassifierModelSpec::new(
                "inception/mercury-decide:free",
                "Inception: Mercury Decide (free)",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                65536,
            )
            .with_rates(0.0, 0.0, 0.0, 0.0)
            .with_image_input(),
            ClassifierModelSpec::new(
                "jaredpalmer/kev-4b",
                "Jared Palmer: Kev 4B",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                8192,
            )
            .with_rates(0.042, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "liquid/d1",
                "LiquidAI: d1",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                65536,
            )
            .with_rates(0.02, 0.0, 0.02, 0.0),
            ClassifierModelSpec::new(
                "microsoft/microsoft-decision-1",
                "Microsoft: Microsoft-Decision-1",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                32768,
            )
            .with_rates(0.042, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "nace-ai/drex-v1.5",
                "Nace.AI: Drex v1.5",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                131072,
            )
            .with_rates(0.04, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "nace-ai/drex-v2.0",
                "Nace.AI: Drex v2.0",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                131072,
            )
            .with_rates(0.06, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "openai/gpt-6-luna-decisions",
                "OpenAI: GPT-6 Luna Decisions",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                1050000,
            )
            .with_rates(0.1, 0.0, 0.0, 0.0)
            .with_image_input(),
            ClassifierModelSpec::new(
                "perplexity/pplx-decider-v1.1-27b",
                "Perplexity: Decider V1.1 27B",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                262144,
            )
            .with_rates(0.02, 0.0, 0.0, 0.0)
            .with_image_input(),
            ClassifierModelSpec::new(
                "respan/span-01",
                "Respan: Span-01",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                4096,
            )
            .with_rates(0.02, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "respan/span-01-lite",
                "Respan: Span-01 Lite",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                4096,
            )
            .with_rates(0.0, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "respan/span-01-lite:free",
                "Respan: Span-01 Lite (free)",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                4096,
            )
            .with_rates(0.0, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "scaledown/classify-1",
                "ScaleDown: Classify-1",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                1000000,
            )
            .with_rates(0.04, 0.0, 0.0, 0.0)
            .with_image_input(),
            ClassifierModelSpec::new(
                "togethercomputer/tev1-4b-experimental",
                "Together: Tev1 4B Experimental",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                32768,
            )
            .with_rates(0.042, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "typesafe/jev-1.13",
                "TypeSafe: Jev 1.13",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                262144,
            )
            .with_rates(0.042, 0.0, 0.0, 0.0)
            .with_image_input(),
            ClassifierModelSpec::new(
                "typesafe/jev-1.14",
                "TypeSafe: Jev 1.14",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                262144,
            )
            .with_rates(0.042, 0.0, 0.0, 0.0)
            .with_image_input(),
            ClassifierModelSpec::new(
                "upstage/solar-decide",
                "Upstage: Solar Decide",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                524288,
            )
            .with_rates(0.05, 0.0, 0.05, 0.0),
            ClassifierModelSpec::new(
                "upstage/solar-decide-flash",
                "Upstage: Solar Decide Flash",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                524288,
            )
            .with_rates(0.05, 0.0, 0.05, 0.0),
            ClassifierModelSpec::new(
                "~perplexity/pplx-decider-latest",
                "Perplexity: Decider Latest",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                262144,
            )
            .with_rates(0.02, 0.0, 0.0, 0.0)
            .with_image_input(),
            ClassifierModelSpec::new(
                "~typesafe/jev-latest",
                "TypeSafe: Jev Latest",
                KnownClassifierApi::TypesafeSystemOne,
                "https://openrouter.ai/api/v1",
                262144,
            )
            .with_rates(0.042, 0.0, 0.0, 0.0)
            .with_image_input(),
        ],
    },
    ClassifierProviderSpec {
        id: "typesafe",
        display_name: "TypeSafe",
        api_key_env: &["TYPESAFE_API_KEY"],
        models: &[ClassifierModelSpec::new(
            "jev-latest",
            "Jev",
            KnownClassifierApi::TypesafeSystemOne,
            "https://api.typesafe.ai/v1/",
            64000,
        )
        .with_rates(0.0, 0.0, 0.0, 0.0)],
    },
    ClassifierProviderSpec {
        id: "vercel-ai-gateway",
        display_name: "vercel-ai-gateway",
        api_key_env: &[],
        models: &[
            ClassifierModelSpec::new(
                "convaiinnovations/laya",
                "Laya",
                KnownClassifierApi::TypesafeSystemOne,
                "https://ai-gateway.vercel.sh/typesafe/v1",
                8192,
            )
            .with_rates(0.0, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "convaiinnovations/laya-free",
                "Laya (Free)",
                KnownClassifierApi::TypesafeSystemOne,
                "https://ai-gateway.vercel.sh/typesafe/v1",
                8192,
            )
            .with_rates(0.0, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "liquid/d1",
                "Liquid d1",
                KnownClassifierApi::TypesafeSystemOne,
                "https://ai-gateway.vercel.sh/typesafe/v1",
                65536,
            )
            .with_rates(0.04, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "microsoft/microsoft-decision-1",
                "Decision-1",
                KnownClassifierApi::TypesafeSystemOne,
                "https://ai-gateway.vercel.sh/typesafe/v1",
                32768,
            )
            .with_rates(0.042, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "openai/gpt-6-luna-decisions",
                "GPT-6 Luna Decisions",
                KnownClassifierApi::TypesafeSystemOne,
                "https://ai-gateway.vercel.sh/typesafe/v1",
                1050000,
            )
            .with_rates(0.1, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "perplexity/pplx-decider-v1.1-27b",
                "Decider V1.1 27B",
                KnownClassifierApi::TypesafeSystemOne,
                "https://ai-gateway.vercel.sh/typesafe/v1",
                262144,
            )
            .with_rates(0.02, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "scaledown/scaledown-classify-1",
                "Classify-1",
                KnownClassifierApi::TypesafeSystemOne,
                "https://ai-gateway.vercel.sh/typesafe/v1",
                4096,
            )
            .with_rates(0.05, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "typesafe-ai/jev",
                "Jev",
                KnownClassifierApi::TypesafeSystemOne,
                "https://ai-gateway.vercel.sh/typesafe/v1",
                32000,
            )
            .with_rates(0.042, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "typesafe-ai/jev-1.13.0",
                "Jev 1.13.0",
                KnownClassifierApi::TypesafeSystemOne,
                "https://ai-gateway.vercel.sh/typesafe/v1",
                32000,
            )
            .with_rates(0.042, 0.0, 0.0, 0.0),
            ClassifierModelSpec::new(
                "typesafe-ai/jev-1.14.0",
                "Jev 1.14.0",
                KnownClassifierApi::TypesafeSystemOne,
                "https://ai-gateway.vercel.sh/typesafe/v1",
                32000,
            )
            .with_rates(0.042, 0.0, 0.0, 0.0),
        ],
    },
];
